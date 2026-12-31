import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { apiDelete, apiGet, apiPost, HttpStatusError, parseTimestampMs } from "../lib/api";
import { resolvePublicHttpsMcpUrl } from "../lib/publicUrl";
import { GEMINI_CONNECTOR_URL, normalizeReleaseVersion } from "../lib/releaseLinks";
import { openAppUpdater } from "../features/updater/UpdateModal";
import { openExternalUrl } from "../lib/tauriDesktop";
import type {
  CredentialsPayload,
  OAuthClientItem,
  StatusPayload,
} from "../lib/api";
import {
  IconCheck,
  IconChevronDown,
  IconCopy,
  IconExternalLink,
  IconKey,
  IconRefresh,
  IconX,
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
  Modal,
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

type RunMode = "cloud" | "local";

const RUN_MODE_OPTIONS: { value: RunMode; label: string }[] = [
  { value: "cloud", label: "云端服务" },
  { value: "local", label: "本机运行" },
];

const LOCAL_TUNNEL_OPTIONS: { value: TunnelMode; label: string }[] = [
  { value: "none", label: "关闭" },
  { value: "quick", label: "临时隧道" },
  { value: "tailscale", label: "Tailscale" },
  { value: "named", label: "命名隧道" },
  { value: "external", label: "外部反代" },
];

const ACCESS_GUIDE_DISMISSED_KEY = "nexus:access-guide-dismissed:v1";

function readGuideDismissed(): boolean {
  try {
    return window.localStorage.getItem(ACCESS_GUIDE_DISMISSED_KEY) === "1";
  } catch {
    return false;
  }
}

function writeGuideDismissed(): void {
  try {
    window.localStorage.setItem(ACCESS_GUIDE_DISMISSED_KEY, "1");
  } catch {
    // ignore storage quota errors
  }
}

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
  const [copiedPinJustNow, setCopiedPinJustNow] = useState(false);
  const [guideDismissed, setGuideDismissed] = useState<boolean>(() => readGuideDismissed());
  const [guideExpanded, setGuideExpanded] = useState(false);
  const prevActiveClientsRef = useRef<number | null>(null);
  const [confirmNamedRoute, setConfirmNamedRoute] = useState(false);
  const [confirmRevokeAll, setConfirmRevokeAll] = useState(false);
  const [confirmActiveRevoke, setConfirmActiveRevoke] = useState<ClassifiedOAuthClient | null>(
    null
  );
  // 云端服务登录 / 改密状态
  const [relayEditing, setRelayEditing] = useState(false);
  const [relayServerUrl, setRelayServerUrl] = useState("");
  const [relayUsername, setRelayUsername] = useState("");
  const [relayPassword, setRelayPassword] = useState("");
  const [relayBusy, setRelayBusy] = useState(false);
  const [confirmRelayLogout, setConfirmRelayLogout] = useState(false);
  const [relayPwModalOpen, setRelayPwModalOpen] = useState(false);
  const [relayCurPw, setRelayCurPw] = useState("");
  const [relayNewPw, setRelayNewPw] = useState("");
  const [relayNewPw2, setRelayNewPw2] = useState("");
  const [relayPwBusy, setRelayPwBusy] = useState(false);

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
  const pairingCode = status?.security?.pairingCode ?? null;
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

  const remoteRelayServerUrl =
    status?.relay?.serverUrl ?? status?.tunnel?.relay?.serverUrl ?? "";
  const remoteRelayUsername =
    status?.relay?.username ?? status?.tunnel?.relay?.username ?? "";
  const syncedRelayServerRef = useRef<string>("");
  const syncedRelayUserRef = useRef<string>("");

  useEffect(() => {
    if (
      remoteRelayServerUrl &&
      remoteRelayServerUrl !== syncedRelayServerRef.current
    ) {
      syncedRelayServerRef.current = remoteRelayServerUrl;
      setRelayServerUrl((prev) => (prev ? prev : remoteRelayServerUrl));
    }
    if (
      remoteRelayUsername &&
      remoteRelayUsername !== syncedRelayUserRef.current
    ) {
      syncedRelayUserRef.current = remoteRelayUsername;
      setRelayUsername((prev) => (prev ? prev : remoteRelayUsername));
    }
  }, [remoteRelayServerUrl, remoteRelayUsername]);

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

  // 首次配对成功后自动收起临时引导胶囊
  useEffect(() => {
    const prev = prevActiveClientsRef.current;
    prevActiveClientsRef.current = activeClientCount;
    if (prev === 0 && activeClientCount > 0 && !guideDismissed) {
      setGuideDismissed(true);
      writeGuideDismissed();
    }
  }, [activeClientCount, guideDismissed]);

  const handleDismissGuide = () => {
    setGuideDismissed(true);
    setGuideExpanded(false);
    writeGuideDismissed();
  };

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
      const patched = await apiPost<StatusPayload>(
        open ? "/api/pairing/open" : "/api/pairing/lock"
      );
      toast(
        open ? "配对已开启，请在授权页输入 6 位验证码" : "配对已锁定",
        "success"
      );
      if (patched && typeof patched === "object" && "security" in patched) {
        await onRefresh(patched);
      } else {
        await onRefresh();
      }
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setPairingBusy(false);
    }
  };

  const handleCopyPairingPin = async () => {
    if (!pairingCode) return;
    try {
      await navigator.clipboard.writeText(pairingCode);
      setCopiedPinJustNow(true);
      window.setTimeout(() => setCopiedPinJustNow(false), 1800);
      toast("已复制配对验证码", "success");
    } catch {
      toast("复制失败", "error");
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

  const handleSwitchTunnelMode = async (mode: TunnelMode, customToast?: string) => {
    const seq = ++modeReqSeqRef.current;
    setOptimisticMode(mode);
    const labels: Record<TunnelMode, string> = {
      none: "已关闭公网隧道",
      relay: "已切换至云端服务",
      external: "已切换至外部反代",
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
      toast(customToast ?? labels[mode], "success");
      void load(true);
    } catch (err) {
      if (seq !== modeReqSeqRef.current) return;
      setOptimisticMode(null);
      toast((err as Error).message, "error");
    }
  };

  const handleSwitchRunMode = (next: RunMode) => {
    if (next === displayRunMode) return;
    setRelayEditing(false);
    if (next === "cloud") {
      void handleSwitchTunnelMode("relay", "已切换至云端服务");
    } else {
      void handleSwitchTunnelMode("none", "已切换至本机运行");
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
          toast(`连通正常（${res.probe.ms ?? 0}ms）`, "success");
        } else {
          toast(`连通失败：${res.probe.error || "探测未通过"}`, "error");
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

  const handleRelayLogin = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (relayBusy) return;
    const srv = relayServerUrl.trim();
    const user = relayUsername.trim();
    if (!srv || !user || !relayPassword) {
      toast("请填写服务器地址、账号和密码", "error");
      return;
    }
    setRelayBusy(true);
    try {
      const res = await apiPost<{ ok?: boolean; username?: string; status?: StatusPayload }>(
        "/api/relay/login",
        { serverUrl: srv, username: user, password: relayPassword }
      );
      setRelayPassword("");
      setRelayEditing(false);
      if (res?.status) {
        await onRefresh(res.status);
      } else {
        await onRefresh();
      }
      await load(true);
      toast(`已连接云端服务（${res?.username || user}）`, "success");
    } catch (err) {
      const msg = (err as Error).message || String(err);
      const isUpgrade426 =
        (err instanceof HttpStatusError && err.status === 426) ||
        /客户端版本过低|升级至\s*v\d+\.\d+\.\d+/i.test(msg);
      if (isUpgrade426) {
        const match = msg.match(/\bv(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)/i);
        const minVersion = match ? normalizeReleaseVersion(match[1]) || null : null;
        openAppUpdater({ check: true, required: true, minVersion });
      }
      toast(msg, "error");
    } finally {
      setRelayBusy(false);
    }
  };

  const handleRelayLogout = async () => {
    setRelayBusy(true);
    try {
      const res = await apiPost<{ ok?: boolean; status?: StatusPayload }>("/api/relay/logout", {});
      setConfirmRelayLogout(false);
      setRelayEditing(false);
      setRelayPassword("");
      if (res?.status) {
        await onRefresh(res.status);
      } else {
        await onRefresh();
      }
      await load(true);
      toast("已退出云端服务并切回本机运行", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setRelayBusy(false);
    }
  };

  const handleRelayChangePassword = async () => {
    if (relayPwBusy) return;
    if (!relayCurPw || !relayNewPw) {
      toast("请填写当前密码与新密码", "error");
      return;
    }
    if (relayNewPw.length < 8) {
      toast("新密码长度至少需要 8 位", "error");
      return;
    }
    if (relayNewPw !== relayNewPw2) {
      toast("两次输入的新密码不一致", "error");
      return;
    }
    setRelayPwBusy(true);
    try {
      const res = await apiPost<{ ok?: boolean; status?: StatusPayload }>(
        "/api/relay/change-password",
        { currentPassword: relayCurPw, newPassword: relayNewPw }
      );
      setRelayPwModalOpen(false);
      setRelayCurPw("");
      setRelayNewPw("");
      setRelayNewPw2("");
      if (res?.status) {
        await onRefresh(res.status);
      } else {
        await onRefresh();
      }
      toast("密码已更新，云端连接已自动恢复", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setRelayPwBusy(false);
    }
  };

  const isTenantSpace = Boolean(status?.tenantSlug);
  const isPureRelay = Boolean(status?.localExecutorDisabled);
  const isRemoteAdmin = Boolean(status?.remoteAdminMode);
  const hideHostTunnel = isTenantSpace || isPureRelay || isRemoteAdmin;
  const relayInfo = status?.relay ?? status?.tunnel?.relay ?? null;
  const relayConfigured = Boolean(relayInfo?.configured);
  const activeMcpUrl = resolvePublicHttpsMcpUrl({
    candidates: [creds?.publicUrl, status?.publicUrl, status?.tunnel?.publicUrl],
    tenantSlug: status?.tenantSlug,
  });
  const localListenUrl = creds?.url || "";
  const savedPublicUrl = (status?.publicUrl ?? "").trim();
  const urlDirty = publicUrlInput.trim() !== savedPublicUrl;

  const tunnelView = deriveTunnelView(status);
  const currentTunnelMode: TunnelMode = tunnelView.mode;
  const displayTunnelMode: TunnelMode = optimisticMode ?? currentTunnelMode;
  const displayRunMode: RunMode = displayTunnelMode === "relay" ? "cloud" : "local";
  const showRelayLoginForm =
    displayRunMode === "cloud" &&
    (!relayConfigured || relayEditing || Boolean(relayInfo?.authFailed));
  const showPublicUrlRow =
    displayRunMode === "local" &&
    (displayTunnelMode === "external" || displayTunnelMode === "named");
  const isModeTransitioning =
    optimisticMode !== null && optimisticMode !== currentTunnelMode;
  const tunnelAssignedUrl = status?.tunnel?.publicUrl || status?.tunnel?.url || "";
  const tailscaleApprovalUrl = tunnelView.tailscaleApprovalUrl;
  const tunnelTone = tunnelView.tone;
  const tunnelShortLabel = tunnelView.shortLabel;
  const hasPublicHttps = Boolean(activeMcpUrl);
  const isLocalOnlyEndpoint = !hasPublicHttps;
  const tunnelSectionRef = useRef<HTMLDivElement | null>(null);
  const canQuickStartTunnel =
    !hideHostTunnel &&
    displayRunMode === "local" &&
    (displayTunnelMode === "none" || (tunnelView.canToggle && !tunnelView.running));
  const scrollToTunnelConfig = () => {
    tunnelSectionRef.current?.scrollIntoView({ behavior: "smooth", block: "center" });
  };
  const handleQuickStartPublicHttps = async () => {
    if (tunnelBusy) return;
    setTunnelBusy(true);
    try {
      if (displayTunnelMode === "none") {
        await apiPost<StatusPayload>("/api/tunnel", { action: "mode", mode: "quick" });
      }
      await apiPost<StatusPayload>("/api/tunnel", { action: "start" });
      toast("正在开启临时公网隧道…", "success");
      await onRefresh();
      await load(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setTunnelBusy(false);
    }
  };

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
    LOCAL_TUNNEL_OPTIONS.find((o) => o.value === currentTunnelMode)?.label ?? "";
  const showLocalTunnelStatus =
    !isModeTransitioning &&
    currentTunnelMode !== "none" &&
    currentTunnelMode !== "relay" &&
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

      {/* 1. AI 接入卡片（顶部悬浮临时初次接入胶囊） */}
      <div className="ac-access-stack">
        {(!guideDismissed || (status?.security?.authorizedClients ?? 0) === 0) && (
          <div
            className={`ac-guide-pill${guideExpanded ? " is-expanded" : ""}`}
            role="region"
            aria-label="初次使用接入引导"
          >
            <div className="ac-guide-pill__bar">
              <button type="button" className="ac-guide-pill__trigger" aria-expanded={guideExpanded} onClick={() => setGuideExpanded((v) => !v)}>
                <span className={`ac-guide-pill__dot`} aria-hidden="true" />
                <span className="ac-guide-pill__title">初次使用如何接入？</span>
                <span className="ac-guide-pill__sep" aria-hidden="true" />
                <span className="ac-guide-pill__summary">
                  {!hasPublicHttps
                    ? "前提：Gemini 强制要求公网 HTTPS，请先完成第 1 步开启公网入口"
                    : "公网 HTTPS 已就绪 · 开启配对拿 6 位码，Gemini 仅填网址（ID 与密钥留空）"}
                </span>
                <span className="ac-guide-pill__more">
                  {guideExpanded ? "收起" : "步骤"}
                  <IconChevronDown size={13} className={`ac-guide-pill__chev${guideExpanded ? " is-open" : ""}`} />
                </span>
              </button>
              <button type="button" className="ac-guide-pill__close" aria-label="关闭引导" title="不再显示" onClick={handleDismissGuide}>
                <IconX size={13} />
              </button>
            </div>
            <div className="ac-guide-pill__panel" aria-hidden={!guideExpanded} inert={!guideExpanded ? true : undefined}>
              <div className="ac-guide-pill__panel-inner">
                <div className="ac-guide-pill__steps">
                  <div className={`ac-guide-step${!hasPublicHttps ? "" : ""}`}>
                    <div className="ac-guide-step__head">
                      <span className={`ac-guide-step__num${hasPublicHttps ? " is-done" : ""}`}>{hasPublicHttps ? <IconCheck size={11} /> : "1"}</span>
                      <span className="ac-guide-step__title">开启公网 HTTPS 入口</span>
                    </div>
                    <p className="ac-guide-step__desc">Gemini 仅支持公网 HTTPS 访问，请先开启临时/命名隧道、连接云端或配置自有 HTTPS 反代域名</p>
                    <div className="ac-guide-step__act">
                      {hasPublicHttps ? (
                        <span className="ac-guide-chip is-done">✓ 公网 HTTPS 已就绪</span>
                      ) : canQuickStartTunnel ? (
                        <>
                          <button type="button" className="ac-guide-chip is-accent" disabled={tunnelBusy} onClick={() => void handleQuickStartPublicHttps()}>
                            {tunnelBusy ? "开启中…" : "一键开启临时隧道"}
                          </button>
                          <button type="button" className="ac-guide-chip" onClick={scrollToTunnelConfig}>去下方配置 HTTPS ↓</button>
                        </>
                      ) : !hideHostTunnel ? (
                        <button type="button" className="ac-guide-chip is-accent" onClick={scrollToTunnelConfig}>去下方配置 HTTPS ↓</button>
                      ) : (
                        <button type="button" className="ac-guide-chip" disabled>需先配置公网 HTTPS</button>
                      )}
                    </div>
                  </div>
                  <div className={`ac-guide-step${!hasPublicHttps ? " is-locked" : ""}`}>
                    <div className="ac-guide-step__head">
                      <span className={`ac-guide-step__num${!hasPublicHttps ? " is-locked" : !locked ? " is-done" : ""}`}>{hasPublicHttps && !locked ? <IconCheck size={11} /> : "2"}</span>
                      <span className="ac-guide-step__title">开启配对拿 6 位码</span>
                    </div>
                    <p className="ac-guide-step__desc">公网 HTTPS 就绪后生成 5 分钟有效的一次性验证码，并复制下方公网 MCP 网址</p>
                    <div className="ac-guide-step__act">
                      {!hasPublicHttps ? (
                        <button type="button" className="ac-guide-chip" disabled title="请先完成第 1 步开启公网 HTTPS">需先就绪 HTTPS</button>
                      ) : locked ? (
                        <button type="button" className="ac-guide-chip is-accent" disabled={pairingBusy} onClick={() => void handlePairing(true)}>{pairingBusy ? "开启中…" : "立即开启"}</button>
                      ) : pairingCode ? (
                        <button type="button" className="ac-guide-chip is-code" title="点击复制 6 位配对验证码" onClick={() => void handleCopyPairingPin()}>
                          6 位码: {pairingCode.length === 6 ? `${pairingCode.slice(0, 3)} ${pairingCode.slice(3)}` : pairingCode}
                        </button>
                      ) : (
                        <span className="ac-guide-chip is-done">已开启配对</span>
                      )}
                    </div>
                  </div>
                  <div className={`ac-guide-step${!hasPublicHttps ? " is-locked" : ""}`}>
                    <div className="ac-guide-step__head">
                      <span className={`ac-guide-step__num${!hasPublicHttps ? " is-locked" : ""}`}>3</span>
                      <span className="ac-guide-step__title">Gemini 填网址并输码批准</span>
                    </div>
                    <p className="ac-guide-step__desc">弹窗手动粘贴公网 HTTPS 网址（ID 与密钥留空），在跳转授权页填入 6 位码批准</p>
                    <div className="ac-guide-step__act">
                      <button
                        type="button"
                        className={hasPublicHttps ? "ac-guide-chip is-accent" : "ac-guide-chip"}
                        disabled={!hasPublicHttps}
                        title={!hasPublicHttps ? "请先完成第 1 步开启公网 HTTPS" : "打开 Gemini 连接器配置页"}
                        onClick={() => { void openExternalUrl(GEMINI_CONNECTOR_URL).then((ok) => { if (!ok) toast("未能打开浏览器", "error"); }); }}
                      >
                        Gemini
                        <IconExternalLink size={11} />
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          </div>
        )}

      <Card>
        <CardHead
          title={
            <span className="nx-row" style={{ gap: 6 }}>
              <span>AI 接入</span>
              <InfoTip
                label="接入步骤"
                summary="支持 OAuth 2.1 自动注册，无需手动填写客户端 ID 或密钥"
                items={[
                  {
                    label: "1. 复制地址",
                    desc: "根目录 /mcp 对应当前登录账号，子账号则为专属 /t/<账号>/mcp",
                  },
                  { label: "2. 开启配对", desc: "点击开启配对获取一次性 6 位验证码，5 分钟有效" },
                  {
                    label: "3. 留空直连",
                    desc: "在 Gemini 只填 MCP 网址，客户端 ID 与密钥留空，授权页输入 6 位验证码批准后自动上锁",
                  },
                ]}
              />
            </span>
          }
          trailing={
            <div className="nx-row" style={{ gap: 10 }}>
              {!locked ? (
                <StatusIndicator
                  tone="info"
                  label={remainingText ? `配对中 · ${remainingText}` : "配对中"}
                />
              ) : activeClientCount > 0 ? (
                <StatusIndicator tone="success" label={`已连 ${activeClientCount}`} />
              ) : null}
              <Button
                size="xs"
                variant="ghost"
                disabled={!hasPublicHttps}
                title={!hasPublicHttps ? "请先开启公网 HTTPS 入口" : "打开 Gemini 连接器配置页"}
                onClick={() => {
                  void openExternalUrl(GEMINI_CONNECTOR_URL).then((ok) => {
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
          <div className={`ac-endpoint-bar${!locked ? " is-pairing" : ""}`}>
            <div className="ac-endpoint-bar__left">
              <span className="ac-endpoint-url" title={activeMcpUrl || localListenUrl}>
                {activeMcpUrl || "公网 HTTPS 未就绪 · Gemini 仅支持公网 HTTPS 接入"}
              </span>
              {isLocalOnlyEndpoint && <Badge tone="neutral">未就绪</Badge>}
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
              {!hasPublicHttps ? (
                canQuickStartTunnel ? (
                  <Button size="sm" variant="primary" disabled={tunnelBusy} onClick={() => void handleQuickStartPublicHttps()}>
                    {tunnelBusy ? "开启中…" : "一键开启公网隧道"}
                  </Button>
                ) : !hideHostTunnel ? (
                  <Button size="sm" variant="primary" onClick={scrollToTunnelConfig}>配置公网 HTTPS ↓</Button>
                ) : (
                  <Button size="sm" variant="standard" disabled title="请先就绪公网 HTTPS 入口">需先就绪 HTTPS</Button>
                )
              ) : locked ? (
                <Button size="sm" variant="primary" disabled={pairingBusy} onClick={() => void handlePairing(true)}>
                  {pairingBusy ? "开启中…" : "开启配对"}
                </Button>
              ) : (
                <Button size="sm" variant="tonal" disabled={pairingBusy} onClick={() => void handlePairing(false)}>
                  {pairingBusy ? "锁定中…" : "锁定"}
                </Button>
              )}
            </div>
          </div>

          {!locked && pairingCode && (
            <div className="ac-pin-bar" role="status" aria-live="polite">
              <div className="ac-pin-bar__left">
                <span className="ac-pin-bar__dot" aria-hidden="true" />
                <span className="ac-pin-bar__label">配对验证码</span>
                <button
                  type="button"
                  className="ac-pin-code"
                  title="点击复制 6 位配对验证码"
                  onClick={() => void handleCopyPairingPin()}
                >
                  {pairingCode.length === 6
                    ? `${pairingCode.slice(0, 3)} ${pairingCode.slice(3)}`
                    : pairingCode}
                </button>
                <span className="ac-pin-bar__hint">单次有效 · 授权后自动上锁</span>
              </div>
              <div className="ac-pin-bar__right">
                {remainingText && <span className="ac-pin-bar__timer">{remainingText}</span>}
                <Button
                  size="xs"
                  variant="ghost"
                  onClick={() => void handleCopyPairingPin()}
                >
                  {copiedPinJustNow ? <IconCheck size={13} /> : <IconCopy size={13} />}
                  {copiedPinJustNow ? "已复制" : "复制"}
                </Button>
              </div>
            </div>
          )}
        </div>

        {!hideHostTunnel && (
          <div ref={tunnelSectionRef}>
          <KvList className="ac-local-kv">
            <KvRow
              label={
                <>
                  <span>运行模式</span>
                  <InfoTip
                    label="运行模式"
                    items={[
                      {
                        label: "云端服务",
                        desc: "登录自建云端服务打通公网，历史记录与工作区仍保存在本机",
                      },
                      {
                        label: "本机运行",
                        desc: "不连云端直接本机运行，可按需开启本机公网隧道",
                      },
                    ]}
                  />
                </>
              }
            >
              <Segmented
                size="sm"
                value={displayRunMode}
                options={RUN_MODE_OPTIONS}
                onChange={handleSwitchRunMode}
              />
              {isModeTransitioning && (
                <StatusIndicator tone="neutral" label="切换中" />
              )}
            </KvRow>

            {displayRunMode === "cloud" && (
              <KvRow
                label={
                  <>
                    <span>云端账号</span>
                    <InfoTip
                      label="云端账号"
                      summary="云端服务仅负责转发加密流量，会话记录、工作区与授权凭证均保存在本机"
                    />
                  </>
                }
                actions={
                  relayConfigured && !showRelayLoginForm ? (
                    <div className="nx-row" style={{ gap: 6 }}>
                      {!isModeTransitioning &&
                        tunnelView.state === "down" &&
                        !relayInfo?.authFailed && (
                          <Button
                            size="xs"
                            variant="primary"
                            disabled={tunnelBusy || relayBusy}
                            onClick={() =>
                              void handleTunnelAction(
                                { action: "start" },
                                "正在重新连接云端服务"
                              )
                            }
                          >
                            重连
                          </Button>
                        )}
                      {!isModeTransitioning && (
                        <Button
                          size="xs"
                          variant="ghost"
                          disabled={tunnelBusy || relayBusy}
                          onClick={() =>
                            void handleTunnelAction({ action: "probe" }, "探测完成")
                          }
                        >
                          <IconRefresh
                            size={13}
                            className={tunnelBusy ? "is-spinning" : ""}
                          />
                          探测
                        </Button>
                      )}
                      <Button
                        size="xs"
                        variant="ghost"
                        disabled={relayBusy}
                        onClick={() => {
                          setRelayCurPw("");
                          setRelayNewPw("");
                          setRelayNewPw2("");
                          setRelayPwModalOpen(true);
                        }}
                      >
                        <IconKey size={13} />
                        改密
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        disabled={relayBusy}
                        onClick={() => {
                          setRelayServerUrl(relayInfo?.serverUrl ?? "");
                          setRelayUsername(relayInfo?.username ?? "");
                          setRelayPassword("");
                          setRelayEditing(true);
                        }}
                      >
                        切换
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        className="nx-btn--hover-danger"
                        disabled={relayBusy}
                        onClick={() => setConfirmRelayLogout(true)}
                      >
                        退出
                      </Button>
                    </div>
                  ) : undefined
                }
              >
                {showRelayLoginForm ? (
                  <form
                    className="ac-relay-form"
                    onSubmit={(e) => void handleRelayLogin(e)}
                  >
                    <TextInput
                      size="sm"
                      mono
                      className="ac-relay-form__url"
                      value={relayServerUrl}
                      onChange={setRelayServerUrl}
                      placeholder="https://nexus.example.com"
                      disabled={relayBusy}
                    />
                    <TextInput
                      size="sm"
                      mono
                      className="ac-relay-form__user"
                      value={relayUsername}
                      onChange={setRelayUsername}
                      placeholder="账号"
                      disabled={relayBusy}
                    />
                    <input
                      type="password"
                      className="nx-input nx-input--sm nx-mono ac-relay-form__pw"
                      value={relayPassword}
                      onChange={(e) => setRelayPassword(e.target.value)}
                      placeholder="密码"
                      autoComplete="current-password"
                      disabled={relayBusy}
                    />
                    <div className="nx-row" style={{ gap: 6 }}>
                      <Button
                        size="xs"
                        variant="primary"
                        type="submit"
                        disabled={
                          relayBusy ||
                          !relayServerUrl.trim() ||
                          !relayUsername.trim() ||
                          !relayPassword
                        }
                      >
                        {relayBusy ? "连接中…" : "登录"}
                      </Button>
                      {relayConfigured && relayEditing && (
                        <Button
                          size="xs"
                          variant="ghost"
                          type="button"
                          disabled={relayBusy}
                          onClick={() => {
                            setRelayEditing(false);
                            setRelayPassword("");
                          }}
                        >
                          取消
                        </Button>
                      )}
                    </div>
                  </form>
                ) : (
                  <div className="ac-relay-summary">
                    <CodeTag title={relayInfo?.serverUrl ?? ""}>
                      {relayInfo?.serverUrl || "未配置"}
                    </CodeTag>
                    <span className="nx-muted">·</span>
                    <span className="nx-strong">{relayInfo?.username || "—"}</span>
                    {relayInfo?.role === "admin" && <Badge tone="brand">管理员</Badge>}
                    {!isModeTransitioning && (
                      <StatusIndicator tone={tunnelTone} label={tunnelShortLabel} />
                    )}
                  </div>
                )}
              </KvRow>
            )}

            {displayRunMode === "local" && (
              <KvRow
                label={
                  <>
                    <span>公网隧道</span>
                    <InfoTip
                      label="公网隧道"
                      items={[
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
                        {
                          label: "外部反代",
                          desc: "复用自建 SSH 隧道或反代入口，填好公网 URL 后可点探测验活",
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
                  value={displayTunnelMode === "relay" ? "none" : displayTunnelMode}
                  options={LOCAL_TUNNEL_OPTIONS}
                  onChange={(mode) => void handleSwitchTunnelMode(mode)}
                />
                {isModeTransitioning ? (
                  <StatusIndicator tone="neutral" label="切换中" />
                ) : (
                  <>
                    {showLocalTunnelStatus && (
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
            )}

            {showPublicUrlRow && (
              <KvRow
                label={
                  <>
                    <span>公网 URL</span>
                    <InfoTip
                      label="公网 URL"
                      summary="外部反代或命名隧道模式下填写对外域名，留空则沿用本机或隧道分配地址"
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
          </KvList>
          </div>
        )}
      </Card>
      </div>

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
        open={confirmRelayLogout}
        title="退出云端服务"
        message="退出后将断开当前云端连接并切回本机运行，本机历史记录与工作区不受影响"
        confirmLabel="退出"
        danger
        onConfirm={() => void handleRelayLogout()}
        onCancel={() => setConfirmRelayLogout(false)}
      />

      <Modal
        open={relayPwModalOpen}
        title="修改云端密码"
        width={400}
        onClose={() => !relayPwBusy && setRelayPwModalOpen(false)}
        footer={
          <>
            <Button size="sm" disabled={relayPwBusy} onClick={() => setRelayPwModalOpen(false)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={relayPwBusy}
              onClick={() => void handleRelayChangePassword()}
            >
              {relayPwBusy ? "提交中…" : "确认修改"}
            </Button>
          </>
        }
      >
        <form
          className="nx-stack"
          onSubmit={(e) => {
            e.preventDefault();
            void handleRelayChangePassword();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="relay-cur-pw">
              当前密码
            </label>
            <input
              id="relay-cur-pw"
              type="password"
              autoFocus
              className="nx-input nx-input--sm nx-mono"
              value={relayCurPw}
              onChange={(e) => setRelayCurPw(e.target.value)}
              autoComplete="current-password"
              disabled={relayPwBusy}
            />
          </div>
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="relay-new-pw">
              新密码
            </label>
            <input
              id="relay-new-pw"
              type="password"
              className="nx-input nx-input--sm nx-mono"
              value={relayNewPw}
              onChange={(e) => setRelayNewPw(e.target.value)}
              placeholder="至少 8 位，需含字母与数字"
              autoComplete="new-password"
              disabled={relayPwBusy}
            />
          </div>
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="relay-new-pw2">
              确认新密码
            </label>
            <input
              id="relay-new-pw2"
              type="password"
              className="nx-input nx-input--sm nx-mono"
              value={relayNewPw2}
              onChange={(e) => setRelayNewPw2(e.target.value)}
              autoComplete="new-password"
              disabled={relayPwBusy}
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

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
