import { useState } from "react";
import { apiPost, parseTimestampMs } from "../lib/api";
import type { StatusPayload } from "../lib/api";
import { deriveTunnelView } from "../features/access/tunnelStatus.mjs";
import { resolvePublicHttpsMcpUrl } from "../lib/publicUrl";
import { GEMINI_CONNECTOR_URL, RECOMMENDED_MEMORY_PROMPT } from "../lib/releaseLinks";
import { openExternalUrl } from "../lib/tauriDesktop";
import { writeClipboardText } from "../features/workspace/workspaceUtils";
import { IconCheck, IconExternalLink, IconPower, IconRefresh } from "../components/Icons";
import {
  Button,
  Card,
  CardHead,
  CodeTag,
  CopyButton,
  KvList,
  KvRow,
  PageHead,
  StatItem,
  StatStrip,
  StatusIndicator,
  useToast,
} from "../components/ui";
import { openAppUpdater } from "../features/updater/UpdateModal";

function formatPath(p?: string): string {
  return (p ?? "").replace(/\\/g, "/");
}

function formatUptime(startedAt?: string): string {
  const ts = parseTimestampMs(startedAt);
  if (!ts) return "刚刚启动";
  const sec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (sec < 60) return `${sec} 秒`;
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min} 分钟`;
  const hr = Math.floor(min / 60);
  const remMin = min % 60;
  if (hr < 24) return remMin > 0 ? `${hr} 小时 ${remMin} 分` : `${hr} 小时`;
  const days = Math.floor(hr / 24);
  const remHr = hr % 24;
  return remHr > 0 ? `${days} 天 ${remHr} 小时` : `${days} 天`;
}

export interface DashboardPageProps {
  status: StatusPayload | null;
  targetCount: number;
  defaultRoot: string;
  activeSessions: number;
  dormantSessions: number;
  nodeCount?: number;
  onlineNodeCount?: number;
  svcBusy: boolean;
  onServiceAction: (action: "start" | "stop" | "restart" | "reload") => void;
  onRefreshStatus?: () => void | Promise<unknown>;
  onNavigate: (tab: "workspace" | "jobs" | "nodes" | "access" | "userscript" | "advanced") => void;
}

export function DashboardPage({
  status,
  targetCount,
  defaultRoot,
  activeSessions,
  dormantSessions,
  nodeCount = 0,
  onlineNodeCount = 0,
  svcBusy,
  onServiceAction,
  onRefreshStatus,
  onNavigate,
}: DashboardPageProps) {
  const toast = useToast();
  const [tunnelBusy, setTunnelBusy] = useState(false);
  const [pairingBusy, setPairingBusy] = useState(false);
  const execOk = status?.executor?.ok !== false && status?.executor?.state !== "offline";
  const svcRunning = status?.service?.state === "running";
  const healthy = svcRunning && execOk;
  const mcpPort = status?.service?.port ?? 8787;
  const localUrl = status?.service?.url || `http://127.0.0.1:${mcpPort}/mcp`;
  const effectiveRoot = formatPath(defaultRoot || status?.root);
  const tunnelView = deriveTunnelView(status);
  const publicUrl = tunnelView.publicUrl;

  const handleToggleTunnel = async () => {
    if (!tunnelView.canToggle || tunnelBusy) return;
    setTunnelBusy(true);
    try {
      await apiPost("/api/tunnel", { action: tunnelView.nextAction });
      toast(tunnelView.running ? "已停止公网隧道" : "已启动公网隧道", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      try {
        await onRefreshStatus?.();
      } catch {
        // 状态刷新失败时仍释放按钮禁用态，避免界面卡死
      } finally {
        setTunnelBusy(false);
      }
    }
  };

  const isPureRelay = Boolean(status?.localExecutorDisabled);
  const authorizedClients = status?.security?.authorizedClients ?? 0;
  const locked = status?.security?.locked ?? true;
  const pairingCode = status?.security?.pairingCode ?? null;
  const showUnboundGuide = status !== null && authorizedClients === 0;
  const execLatency = status?.executor?.ms;
  const totalOnlineDevices = isPureRelay ? onlineNodeCount : onlineNodeCount + (execOk ? 1 : 0);
  const totalDevices = isPureRelay ? nodeCount : nodeCount + 1;
  const showDevicesTab = !isPureRelay || nodeCount > 1;
  const mcpPublicUrl = resolvePublicHttpsMcpUrl({
    candidates: [publicUrl, status?.publicUrl, status?.tunnel?.publicUrl],
    tenantSlug: status?.tenantSlug,
  });
  const hasPublicHttps = Boolean(mcpPublicUrl);
  const isCloudMode = tunnelView.mode === "relay";

  const handleOpenPairing = async () => {
    if (pairingBusy) return;
    setPairingBusy(true);
    try {
      await apiPost("/api/pairing/open");
      toast("已开启 5 分钟配对窗口", "success");
      await onRefreshStatus?.();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setPairingBusy(false);
    }
  };

  const handleCopyText = async (text: string, okMsg: string) => {
    const ok = await writeClipboardText(text);
    toast(ok ? okMsg : "复制失败，请手动复制", ok ? "success" : "error");
  };

  return (
    <div className="st-page-container">
      {/* 1. Nexus UI 静止锁高 64px 顶部工具条（与左侧 64px 品牌区水平对齐，切页不跳动） */}
      <PageHead
        meta={
          <>
            <StatusIndicator
              tone={healthy ? "success" : svcRunning ? "warning" : "error"}
              label={
                healthy
                  ? isPureRelay
                    ? "云端服务在线"
                    : "Nexus 服务运行中"
                  : svcRunning
                    ? "本机连接异常"
                    : "Nexus 服务已停止"
              }
            />
            <span className="nx-muted">
              {svcRunning ? `已运行 ${formatUptime(status?.startedAt)}` : "服务未启动"}
              {!isPureRelay && (
                <>
                  {" · "}
                  {execOk
                    ? `执行器 ${execLatency !== undefined ? `${execLatency}ms` : "在线"}`
                    : "执行器离线"}
                </>
              )}
              {" · "}
              {!status?.tenantSlug ? (
                <button
                  type="button"
                  className="st-cell-link"
                  title="点击检查最新版本"
                  onClick={() => openAppUpdater({ check: true })}
                >
                  v{status?.version ?? "2.1.0"}
                </button>
              ) : (
                <span>v{status?.version ?? "2.1.0"}</span>
              )}
            </span>
          </>
        }
        actions={
          !isPureRelay ? (
            <>
              <Button
                variant="ghost"
                disabled={svcBusy}
                onClick={() => onServiceAction("reload")}
              >
                <IconRefresh size={15} className={svcBusy ? "is-spinning" : ""} />
                重载
              </Button>
              {!status?.remoteAdminMode && (
                <>
                  <Button
                    disabled={svcBusy}
                    onClick={() => onServiceAction("restart")}
                  >
                    重启
                  </Button>
                  {svcRunning ? (
                    <Button
                      variant="danger"
                      disabled={svcBusy}
                      onClick={() => onServiceAction("stop")}
                    >
                      <IconPower size={15} />
                      停止
                    </Button>
                  ) : (
                    <Button
                      variant="primary"
                      disabled={svcBusy}
                      onClick={() => onServiceAction("start")}
                    >
                      <IconPower size={15} />
                      启动
                    </Button>
                  )}
                </>
              )}
            </>
          ) : undefined
        }
      />

      {/* 下方内容舞台独立轻滑淡入 */}
      <div className="st-stage-body st-stage-in">
        {/* 2. Nexus UI 一体式细线四格统计条 (.st-stat-strip) */}
        <StatStrip>
          <StatItem
            label="活跃会话"
            value={activeSessions}
            liveDot={activeSessions > 0}
            note={dormantSessions > 0 ? `${dormantSessions} 休眠` : undefined}
            onClick={() => onNavigate("workspace")}
          />
          <StatItem
            label="工作项目"
            value={targetCount}
            onClick={() => onNavigate("workspace")}
          />
          <StatItem
            label="在线设备"
            value={totalOnlineDevices}
            unit={totalDevices > 1 ? `/ ${totalDevices}` : undefined}
            onClick={() => onNavigate(showDevicesTab ? "nodes" : "access")}
          />
          <StatItem
            label="AI 客户端"
            value={authorizedClients}
            tone={!locked ? "warning" : "default"}
            note={!locked ? "配对开放中" : undefined}
            onClick={() => onNavigate("access")}
          />
        </StatStrip>

        {/* 3. 单卡收敛连接端点、隧道与沙箱根（零重复状态） */}
        <Card>
          <CardHead
            title="接入状态"
            trailing={
              <div className="nx-row" style={{ gap: 14 }}>
                <button
                  type="button"
                  className="st-cell-link"
                  onClick={() => onNavigate("access")}
                >
                  连接与接入
                </button>
                <button
                  type="button"
                  className="st-cell-link"
                  onClick={() => onNavigate("advanced")}
                >
                  运行参数
                </button>
              </div>
            }
          />
          <KvList>
            <KvRow
              label="MCP 接入地址"
              actions={
                <div className="nx-row" style={{ gap: 6 }}>
                  {!isPureRelay && !isCloudMode && !status?.remoteAdminMode && tunnelView.canToggle ? (
                    <Button
                      size="xs"
                      variant={tunnelView.running ? "danger" : "primary"}
                      disabled={tunnelBusy}
                      onClick={() => void handleToggleTunnel()}
                    >
                      {tunnelBusy ? "处理中…" : tunnelView.running ? "停止隧道" : "启动隧道"}
                    </Button>
                  ) : null}
                  {mcpPublicUrl ? (
                    <CopyButton size="xs" text={mcpPublicUrl} label="复制" />
                  ) : !isPureRelay ? (
                    <Button size="xs" onClick={() => onNavigate("access")}>
                      {isCloudMode ? "登录云端" : "配置公网域名 / 云端 →"}
                    </Button>
                  ) : null}
                </div>
              }
            >
              {mcpPublicUrl ? (
                <>
                  <CodeTag title={mcpPublicUrl}>{mcpPublicUrl}</CodeTag>
                  {!isPureRelay && (
                    <StatusIndicator tone={tunnelView.tone} label={tunnelView.shortLabel} />
                  )}
                </>
              ) : (
                <StatusIndicator tone="neutral" label="公网 HTTPS 未就绪 · Gemini 仅支持公网 HTTPS 接入" />
              )}
            </KvRow>

            {showUnboundGuide && (
              <div className="db-guide-list" role="region" aria-label="首次接入 Gemini MCP">
                <div className="db-guide-row">
                  <div className="db-guide-row__left">
                    <span className={`ac-guide-step__num${hasPublicHttps ? " is-done" : ""}`}>
                      {hasPublicHttps ? <IconCheck size={11} /> : "1"}
                    </span>
                    <span className="db-guide-row__text">
                      <strong>开启公网 HTTPS 入口</strong>
                      {hasPublicHttps
                        ? "公网 HTTPS 已就绪，可复制上方 MCP 网址并开启配对"
                        : "Gemini 强制要求公网 HTTPS（不可填本机 http:// 地址）"}
                    </span>
                  </div>
                  <div className="db-guide-row__act">
                    {hasPublicHttps ? (
                      <StatusIndicator tone="success" label="已就绪" />
                    ) : !isPureRelay && !isCloudMode && !status?.remoteAdminMode && tunnelView.canToggle ? (
                      <Button size="xs" variant="primary" disabled={tunnelBusy} onClick={() => void handleToggleTunnel()}>
                        {tunnelBusy ? "开启中…" : "一键开启公网隧道"}
                      </Button>
                    ) : (
                      <Button size="xs" variant="primary" onClick={() => onNavigate("access")}>
                        配置公网域名
                      </Button>
                    )}
                  </div>
                </div>

                <div className={`db-guide-row${!hasPublicHttps ? " is-locked" : ""}`}>
                  <div className="db-guide-row__left">
                    <span className={`ac-guide-step__num${!hasPublicHttps ? " is-locked" : !locked ? " is-done" : ""}`}>
                      {hasPublicHttps && !locked ? <IconCheck size={11} /> : "2"}
                    </span>
                    <span className="db-guide-row__text">
                      <strong>开启配对拿 6 位码</strong>
                      生成 5 分钟有效的一次性验证码
                    </span>
                  </div>
                  <div className="db-guide-row__act">
                    {!hasPublicHttps ? (
                      <Button size="xs" disabled title="请先完成第 1 步开启公网 HTTPS">
                        需先就绪 HTTPS
                      </Button>
                    ) : locked ? (
                      <Button size="xs" variant="primary" disabled={pairingBusy} onClick={() => void handleOpenPairing()}>
                        {pairingBusy ? "开启中…" : "开启配对"}
                      </Button>
                    ) : pairingCode ? (
                      <button
                        type="button"
                        className="db-guide-code"
                        title="点击复制 6 位配对验证码"
                        onClick={() => void handleCopyText(pairingCode, "已复制 6 位配对码")}
                      >
                        {pairingCode.length === 6 ? `${pairingCode.slice(0, 3)} ${pairingCode.slice(3)}` : pairingCode}
                      </button>
                    ) : (
                      <StatusIndicator tone="info" label="已开启" />
                    )}
                  </div>
                </div>

                <div className={`db-guide-row${!hasPublicHttps ? " is-locked" : ""}`}>
                  <div className="db-guide-row__left">
                    <span className={`ac-guide-step__num${!hasPublicHttps ? " is-locked" : ""}`}>3</span>
                    <span className="db-guide-row__text">
                      <strong>打开 Gemini 填网址并输码批准</strong>
                      弹窗粘贴公网 HTTPS 网址（ID 与密钥留空），输入 6 位码批准
                    </span>
                  </div>
                  <div className="db-guide-row__act">
                    {hasPublicHttps ? (
                      <>
                        <Button
                          size="xs"
                          onClick={() => {
                            void openExternalUrl(GEMINI_CONNECTOR_URL).then((ok) => {
                              if (!ok) toast("未能打开浏览器", "error");
                            });
                          }}
                        >
                          打开 Gemini 连接器
                          <IconExternalLink size={12} />
                        </Button>
                        <button type="button" className="ac-guide-link" onClick={() => onNavigate("userscript")}>
                          油猴脚本
                        </button>
                        <span className="db-guide-dot" aria-hidden="true">·</span>
                        <button
                          type="button"
                          className="ac-guide-link"
                          onClick={() => void handleCopyText(RECOMMENDED_MEMORY_PROMPT, "已复制长期记忆指令")}
                        >
                          复制记忆指令
                        </button>
                      </>
                    ) : (
                      <Button size="xs" disabled title="请先完成第 1 步开启公网 HTTPS">
                        需先就绪 HTTPS
                      </Button>
                    )}
                  </div>
                </div>
              </div>
            )}

            {!isPureRelay && (
              <>
                <KvRow
                  label="本机直连"
                  actions={<CopyButton size="xs" text={localUrl} label="复制" />}
                >
                  <CodeTag title={localUrl}>{localUrl}</CodeTag>
                </KvRow>

                <KvRow
                  label="沙箱根"
                  actions={
                    effectiveRoot ? (
                      <CopyButton size="xs" text={effectiveRoot} label="复制" />
                    ) : undefined
                  }
                >
                  {effectiveRoot ? (
                    <CodeTag title={effectiveRoot}>{effectiveRoot}</CodeTag>
                  ) : (
                    <span className="nx-muted">-</span>
                  )}
                </KvRow>
              </>
            )}
          </KvList>
        </Card>
      </div>
    </div>
  );
}
