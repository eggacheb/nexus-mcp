import React, { useCallback, useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { apiDelete, apiGet, apiPost, formatRelativeTime, parseTimestampMs } from "../lib/api";
import type {
  CredentialsPayload,
  OAuthClientItem,
  OAuthClientUsageState,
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
  KvList,
  KvRow,
  PageHead,
  Segmented,
  StatusIndicator,
  TableCard,
  TextInput,
  useToast,
} from "../components/ui";

type TunnelMode = "none" | "quick" | "tailscale" | "named";

const ACTIVE_USE_WINDOW_MS = 10 * 60 * 1000;
const AUTH_CODE_TTL_MS = 5 * 60 * 1000;

interface ClassifiedOAuthClient {
  raw: OAuthClientItem;
  state: OAuthClientUsageState;
  badgeLabel: string;
  badgeTone: "success" | "neutral" | "warning" | "danger";
  detailText: string;
  createdAtMs: number;
  lastUsedAtMs: number;
}

function shortClientId(clientId: string): string {
  const trimmed = clientId.trim();
  if (trimmed.length <= 20) return trimmed;
  return `${trimmed.slice(0, 12)}…${trimmed.slice(-6)}`;
}

function classifyOAuthClient(c: OAuthClientItem, nowMs: number): ClassifiedOAuthClient {
  const createdAtMs = parseTimestampMs(c.createdAt) ?? 0;
  const authorizedAtMs = parseTimestampMs(c.authorizedAt) ?? 0;
  const lastUsedAtMs = parseTimestampMs(c.lastUsedAt) ?? 0;
  const hasActiveToken =
    typeof c.hasActiveToken === "boolean"
      ? c.hasActiveToken
      : (c.activeAccessTokens ?? c.activeTokens ?? 0) > 0 || (c.activeRefreshTokens ?? 0) > 0;

  let state: OAuthClientUsageState;
  let reason = c.stateDetail?.trim() || "";

  if (c.usageState) {
    state = c.usageState;
  } else if (hasActiveToken) {
    if (lastUsedAtMs > 0) {
      const legacyOnlyIssued =
        authorizedAtMs === 0 &&
        createdAtMs > 0 &&
        Math.max(0, lastUsedAtMs - createdAtMs) <= 2_000 &&
        nowMs - lastUsedAtMs > 30_000;
      if (legacyOnlyIssued) {
        state = "never_used";
        reason = "已授权，尚未发起调用";
      } else if (nowMs - lastUsedAtMs <= ACTIVE_USE_WINDOW_MS) {
        state = "in_use";
      } else {
        state = "idle";
      }
    } else {
      state = "never_used";
      reason = "已授权，尚未发起调用";
    }
  } else if (c.lastError) {
    state = "failed";
    reason = c.lastError;
  } else if (lastUsedAtMs > 0 || authorizedAtMs > 0) {
    state = "expired";
    reason = "令牌已过期";
  } else if (c.hasPendingCode || (createdAtMs > 0 && nowMs - createdAtMs <= AUTH_CODE_TTL_MS)) {
    state = "never_used";
    reason = c.hasPendingCode ? "等待客户端换取令牌" : "等待浏览器授权";
  } else {
    state = "failed";
    reason = "超时未完成握手";
  }

  const createdText = createdAtMs > 0 ? `${formatRelativeTime(createdAtMs)}注册` : "";
  const usedText = lastUsedAtMs > 0 ? formatRelativeTime(lastUsedAtMs) : "";

  if (state === "in_use") {
    return {
      raw: c,
      state,
      badgeLabel: "正在使用",
      badgeTone: "success",
      detailText: [usedText ? `${usedText}活跃` : "正在通信", createdText]
        .filter(Boolean)
        .join(" · "),
      createdAtMs,
      lastUsedAtMs,
    };
  }

  if (state === "idle") {
    return {
      raw: c,
      state,
      badgeLabel: "暂未使用",
      badgeTone: "neutral",
      detailText: [usedText ? `上次活跃 ${usedText}` : "当前闲置", createdText]
        .filter(Boolean)
        .join(" · "),
      createdAtMs,
      lastUsedAtMs,
    };
  }

  if (state === "never_used") {
    return {
      raw: c,
      state,
      badgeLabel: "从未使用",
      badgeTone: "warning",
      detailText: [reason || "尚未发起调用", createdText].filter(Boolean).join(" · "),
      createdAtMs,
      lastUsedAtMs,
    };
  }

  if (state === "expired") {
    return {
      raw: c,
      state,
      badgeLabel: "已过期",
      badgeTone: "neutral",
      detailText: [usedText ? `上次活跃 ${usedText}` : "凭证已过期", createdText]
        .filter(Boolean)
        .join(" · "),
      createdAtMs,
      lastUsedAtMs,
    };
  }

  return {
    raw: c,
    state: "failed",
    badgeLabel: "配对失败",
    badgeTone: "danger",
    detailText: [reason || "未完成握手", createdText].filter(Boolean).join(" · "),
    createdAtMs,
    lastUsedAtMs,
  };
}

function stateSortRank(st: OAuthClientUsageState): number {
  switch (st) {
    case "in_use":
      return 0;
    case "idle":
      return 1;
    case "never_used":
      return 2;
    case "expired":
      return 3;
    case "failed":
      return 4;
  }
}

const BASE_TUNNEL_OPTIONS: { value: TunnelMode; label: string }[] = [
  { value: "none", label: "关闭" },
  { value: "quick", label: "Cloudflare Quick" },
  { value: "tailscale", label: "Tailscale" },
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
  onRefresh: () => void;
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
  const [confirmRevokeAll, setConfirmRevokeAll] = useState(false);
  const [confirmActiveRevoke, setConfirmActiveRevoke] = useState<ClassifiedOAuthClient | null>(
    null
  );

  const load = useCallback(
    async (silent = false): Promise<OAuthClientItem[] | null> => {
      try {
        const [cRes, clRes] = await Promise.all([
          apiGet<CredentialsPayload>("/api/credentials"),
          apiGet<{ clients: OAuthClientItem[] }>("/api/oauth/clients"),
        ]);
        const list = clRes.clients ?? [];
        setCreds(cRes);
        setClients(list);
        setNowMs(Date.now());
        return list;
      } catch (err) {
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
        if (res.clients) setClients(res.clients);
        else await load(true);
        toast(`已清理 ${res.pruned ?? cleanableClients.length} 条失效记录`, "success");
      } catch {
        await Promise.all(
          cleanableClients.map((item) =>
            apiDelete(`/api/oauth/clients/${encodeURIComponent(item.raw.clientId)}`).catch(
              () => undefined
            )
          )
        );
        await load(true);
        toast(`已清理 ${cleanableClients.length} 条失效记录`, "success");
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
      await apiPost("/api/public-url", { publicUrl: val.trim() });
      toast(val.trim() ? "自定义公网 URL 已保存" : "已清空自定义公网 URL", "success");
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
      const res = await apiPost<{ probe?: { ok?: boolean; ms?: number; error?: string } }>(
        "/api/tunnel",
        body
      );
      if (body.action === "probe" && res?.probe) {
        if (res.probe.ok) {
          toast(`隧道可达（${res.probe.ms ?? 0}ms）`, "success");
        } else {
          toast(`隧道不可达：${res.probe.error || "探测未通过"}`, "error");
        }
      } else {
        toast(msg, "success");
      }
      await load(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setTunnelBusy(false);
    }
  };

  const locked = status?.security?.locked ?? true;
  const activeMcpUrl = creds?.publicUrl || creds?.url || "";
  const savedPublicUrl = (status?.publicUrl ?? "").trim();
  const urlDirty = publicUrlInput.trim() !== savedPublicUrl;

  const rawMode = status?.tunnel?.mode ?? "none";
  const currentTunnelMode: TunnelMode =
    rawMode === "quick" || rawMode === "tailscale" || rawMode === "named" ? rawMode : "none";
  const tunnelOptions =
    currentTunnelMode === "named"
      ? [...BASE_TUNNEL_OPTIONS, { value: "named" as const, label: "命名隧道" }]
      : BASE_TUNNEL_OPTIONS;

  const tunnelState = status?.tunnel?.state ?? "";
  const tunnelAssignedUrl = status?.tunnel?.publicUrl || status?.tunnel?.url || "";
  const tunnelReady =
    tunnelState === "running" ||
    tunnelState === "connected" ||
    tunnelState === "online" ||
    Boolean(tunnelAssignedUrl);
  const tunnelTone: "success" | "warning" | "neutral" = tunnelReady
    ? "success"
    : tunnelState === "starting"
      ? "warning"
      : "neutral";
  const rawTunnelLabel = status?.tunnel?.label?.trim() || "";
  const tunnelShortLabel =
    rawTunnelLabel && rawTunnelLabel.length <= 14
      ? rawTunnelLabel
      : tunnelReady
        ? "已连通"
        : tunnelState === "starting"
          ? "启动中"
          : "待就绪";

  const headMetaContent = (
    <StatusIndicator
      tone={locked ? "success" : "warning"}
      label={locked ? "配对门禁已锁定" : "配对窗口开放中（5 分钟）"}
    />
  );

  const headActionsContent = (
    <>
      {cleanableClients.length > 0 && (
        <Button
          disabled={pruningClients}
          onClick={() => void handlePruneInvalid()}
        >
          {pruningClients ? "清理中…" : `清理失效 (${cleanableClients.length})`}
        </Button>
      )}
      {locked ? (
        <Button variant="primary" onClick={() => void handlePairing(true)}>
          开启配对
        </Button>
      ) : (
        <Button variant="tonal" onClick={() => void handlePairing(false)}>
          锁定配对
        </Button>
      )}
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
          meta={
            <>
              {tabSwitcher}
              {headMetaContent}
            </>
          }
          actions={headActionsContent}
        />
      )}

      {/* 统一端点、隧道与令牌键值卡 */}
      <Card>
        <CardHead
          title="接入端点与访问凭据"
          meta="供网页 AI 连接器或远程 MCP 客户端调用"
        />
        <KvList>
          <KvRow
            label="当前 MCP 地址"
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

          <KvRow
            label="内置公网隧道"
            actions={
              currentTunnelMode !== "none" ? (
                <Button
                  size="xs"
                  disabled={tunnelBusy}
                  onClick={() => void handleTunnelAction({ action: "probe" }, "链路探测完成")}
                >
                  <IconRefresh size={13} className={tunnelBusy ? "is-spinning" : ""} />
                  探测
                </Button>
              ) : undefined
            }
          >
            <Segmented
              size="sm"
              disabled={tunnelBusy}
              value={currentTunnelMode}
              options={tunnelOptions}
              onChange={(mode) => {
                const labels: Record<TunnelMode, string> = {
                  none: "已关闭内置隧道",
                  quick: "已切换 Cloudflare Quick",
                  tailscale: "已切换 Tailscale",
                  named: "已切换命名隧道",
                };
                void handleTunnelAction({ action: "mode", mode }, labels[mode]);
              }}
            />
            {currentTunnelMode !== "none" && (
              <StatusIndicator tone={tunnelTone} label={tunnelShortLabel} />
            )}
            {currentTunnelMode !== "none" && tunnelAssignedUrl && (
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
          </KvRow>

          <KvRow
            label="自定义公网 URL"
            actions={
              <>
                {Boolean(savedPublicUrl) && (
                  <Button
                    size="xs"
                    variant="ghost"
                    disabled={savingUrl}
                    onClick={() => void handleSavePublicUrl("")}
                  >
                    清空
                  </Button>
                )}
                <Button
                  size="xs"
                  variant={urlDirty ? "primary" : "standard"}
                  disabled={savingUrl || !urlDirty}
                  onClick={() => void handleSavePublicUrl(publicUrlInput)}
                >
                  {savingUrl ? "保存中…" : "保存"}
                </Button>
              </>
            }
          >
            <TextInput
              size="sm"
              mono
              className="st-url-input"
              value={publicUrlInput}
              onChange={setPublicUrlInput}
              placeholder="https://mcp.yourdomain.com（留空则走内置隧道）"
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.nativeEvent.isComposing && urlDirty) {
                  e.preventDefault();
                  void handleSavePublicUrl(publicUrlInput);
                }
              }}
            />
          </KvRow>

          <KvRow
            label="Bearer 令牌"
            actions={
              <>
                <Button size="xs" variant="ghost" onClick={() => setShowToken(!showToken)}>
                  {showToken ? <IconEyeOff size={14} /> : <IconEye size={14} />}
                  {showToken ? "隐藏" : "显示"}
                </Button>
                <CopyButton size="xs" text={creds?.token ?? ""} label="复制" />
              </>
            }
          >
            <CodeTag>
              {creds?.token ? (showToken ? creds.token : "••••••••••••••••••••••••") : "加载中…"}
            </CodeTag>
          </KvRow>
        </KvList>
      </Card>

      {/* study 3.0 标准数据表格展示 OAuth 授权客户端 */}
      <TableCard
        barLeft={
          <>
            <strong>OAuth 授权客户端</strong>
            <span className="nx-muted">共 {classifiedClients.length} 条记录</span>
          </>
        }
        barRight={
          classifiedClients.length > 1 ? (
            <Button
              size="xs"
              variant="ghost"
              className="vgo-btn--hover-danger"
              onClick={() => setConfirmRevokeAll(true)}
            >
              全部吊销
            </Button>
          ) : undefined
        }
      >
        {classifiedClients.length === 0 ? (
          <div className="st-table-foot-hint">
            <span>暂无已授权客户端，点击右上角「开启配对」后在 AI 客户端完成连接。</span>
          </div>
        ) : (
          <div className="st-table-wrap">
            <table className="st-table">
              <thead>
                <tr>
                  <th>客户端名称</th>
                  <th>使用状态</th>
                  <th>活跃与握手详情</th>
                  <th>客户端 ID</th>
                  <th className="is-right">操作</th>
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
                        <span className="nx-muted">{item.detailText}</span>
                      </td>
                      <td>
                        <CodeTag title={c.clientId}>{shortClientId(c.clientId)}</CodeTag>
                      </td>
                      <td className="is-right">
                        <Button
                          size="xs"
                          variant="ghost"
                          className="vgo-btn--hover-danger"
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
