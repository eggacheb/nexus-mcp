import { useState } from "react";
import { apiPost, parseTimestampMs } from "../lib/api";
import type { StatusPayload } from "../lib/api";
import { deriveTunnelView } from "../features/access/tunnelStatus.mjs";
import { IconPower, IconRefresh } from "../components/Icons";
import {
  Badge,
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
  onNavigate: (tab: "workspace" | "jobs" | "nodes" | "access" | "advanced") => void;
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

  const authorizedClients = status?.security?.authorizedClients ?? 0;
  const locked = status?.security?.locked ?? true;
  const execLatency = status?.executor?.ms;
  const totalOnlineDevices = onlineNodeCount + (execOk ? 1 : 0);
  const totalDevices = nodeCount + 1;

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
                  ? "Nexus 服务运行中"
                  : svcRunning
                    ? "执行器连接异常"
                    : "Nexus 服务已停止"
              }
            />
            <span className="nx-muted">
              {svcRunning ? `已运行 ${formatUptime(status?.startedAt)}` : "服务未启动"}
              {" · "}
              {execOk
                ? `执行器 ${execLatency !== undefined ? `${execLatency}ms` : "在线"}`
                : "执行器离线"}
              {" · "}
              v{status?.version ?? "0.7.0"}
            </span>
          </>
        }
        actions={
          <>
            <Button
              disabled={svcBusy}
              onClick={() => onServiceAction("reload")}
            >
              <IconRefresh size={15} className={svcBusy ? "is-spinning" : ""} />
              重载配置
            </Button>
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
        }
      />

      {/* 下方内容舞台独立轻滑淡入 */}
      <div className="st-stage-body st-stage-in">
        {/* 2. Nexus UI 一体式细线四格统计条 (.st-stat-strip) */}
        <StatStrip>
          <StatItem
            label="活跃会话"
            value={activeSessions}
            unit="个"
            liveDot={activeSessions > 0}
            note={
              dormantSessions > 0
                ? `${dormantSessions} 个历史会话休眠`
                : activeSessions > 0
                  ? "实时连接中"
                  : "当前空闲"
            }
            onClick={() => onNavigate("workspace")}
          />
          <StatItem
            label="工作项目"
            value={targetCount}
            unit="个"
            note="含默认全局工作区"
            onClick={() => onNavigate("workspace")}
          />
          <StatItem
            label="在线节点"
            value={totalOnlineDevices}
            unit={`/ ${totalDevices} 台`}
            note={nodeCount > 0 ? `本机主控 + ${nodeCount} 台远端` : "本机主控进程内直连"}
            onClick={() => onNavigate("nodes")}
          />
          <StatItem
            label="OAuth 客户端"
            value={authorizedClients}
            unit="个"
            tone={!locked ? "warning" : "default"}
            note={locked ? "配对门禁已锁定" : "配对窗口开放中"}
            onClick={() => onNavigate("access")}
          />
        </StatStrip>

        {/* 3. Nexus UI 十二栅格 7 + 5 双栏明细卡 */}
        <div className="st-dash-grid">
          <Card className="st-dash-grid__main">
            <CardHead
              title="连接端点与默认目录"
              trailing={
                <button
                  type="button"
                  className="st-cell-link"
                  onClick={() => onNavigate("access")}
                >
                  入口与安全设置
                </button>
              }
            />
            <KvList>
              <KvRow
                label="公网 MCP 入口"
                actions={
                  publicUrl ? (
                    <CopyButton size="xs" text={publicUrl} label="复制" />
                  ) : (
                    <Button size="xs" onClick={() => onNavigate("access")}>
                      配置隧道
                    </Button>
                  )
                }
              >
                {publicUrl ? (
                  <CodeTag title={publicUrl}>{publicUrl}</CodeTag>
                ) : (
                  <span className="nx-muted">未开启公网隧道，当前仅限本机或局域网访问</span>
                )}
              </KvRow>

              <KvRow
                label="本机直连地址"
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
            </KvList>
          </Card>

          <Card className="st-dash-grid__side">
            <CardHead
              title="运行环境摘要"
              trailing={
                <button
                  type="button"
                  className="st-cell-link"
                  onClick={() => onNavigate("advanced")}
                >
                  运行参数
                </button>
              }
            />
            <KvList>
              <KvRow label="本地执行引擎">
                <StatusIndicator
                  tone={execOk ? "success" : "error"}
                  label={execOk ? `Rust 原生直调 (${execLatency ?? 0}ms)` : "离线"}
                />
              </KvRow>
              <KvRow
                label="公网隧道状态"
                actions={
                  tunnelView.canToggle ? (
                    <Button
                      size="xs"
                      variant={tunnelView.running ? "danger" : "primary"}
                      disabled={tunnelBusy}
                      onClick={() => void handleToggleTunnel()}
                    >
                      {tunnelBusy ? "处理中…" : tunnelView.running ? "停止" : "启动"}
                    </Button>
                  ) : undefined
                }
              >
                <StatusIndicator tone={tunnelView.tone} label={tunnelView.label} />
              </KvRow>
              <KvRow label="注册配对门禁">
                <Badge tone={locked ? "success" : "warning"}>
                  {locked ? "已锁定 · 拒绝陌生注册" : "开放配对中"}
                </Badge>
              </KvRow>
            </KvList>
          </Card>
        </div>
      </div>
    </div>
  );
}
