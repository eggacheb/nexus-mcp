import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import http from "node:http";
import path from "node:path";
import type { AppConfig, TunnelMode } from "./config.js";
import { probeExecutorHandshake } from "./executor.js";
import { redactText } from "./log.js";
import { appRoot, isPackaged } from "./paths.js";
import type { QuickTunnelInfo } from "./quickTunnel.js";
import type { TailscaleInfo } from "./tailscale.js";
import type { TunnelProcessInfo } from "./tunnel.js";
import { VERSION } from "./version.js";

export interface RuntimeIdentity {
  version: string;
  buildId: string;
  startedAt: string;
  pid: number;
}

export interface LastHotswapInfo {
  status: "ok" | "rolled_back" | "failed" | "unknown";
  mode: string;
  at: string;
  detail: string;
}

function computeBuildId(): string {
  try {
    const target = isPackaged ? process.execPath : path.join(appRoot, "dist", "index.js");
    if (!existsSync(target)) return "unknown";
    return createHash("sha256").update(readFileSync(target)).digest("hex").slice(0, 8);
  } catch {
    return "unknown";
  }
}

/** 协议层启动时计算一次运行身份指纹与启动时间，供 /health 与 /api/status 共用 */
const RUNTIME_IDENTITY: RuntimeIdentity = {
  version: VERSION,
  buildId: computeBuildId(),
  startedAt: new Date().toISOString(),
  pid: process.pid,
};

export function getRuntimeIdentity(): RuntimeIdentity {
  return RUNTIME_IDENTITY;
}

/** 只读解析服务日志目录下的 last-hotswap.json，缺失或损坏返回 null，detail 始终脱敏 */
export function readLastHotswap(logDir: string, secret?: string): LastHotswapInfo | null {
  const filePath = path.join(logDir, "last-hotswap.json");
  if (!existsSync(filePath)) return null;
  try {
    const raw = JSON.parse(readFileSync(filePath, "utf8")) as Record<string, unknown>;
    if (!raw || typeof raw !== "object") return null;
    const statusRaw = typeof raw.status === "string" ? raw.status : "unknown";
    const status: LastHotswapInfo["status"] =
      statusRaw === "ok" || statusRaw === "rolled_back" || statusRaw === "failed"
        ? statusRaw
        : "unknown";
    const mode = typeof raw.mode === "string" ? raw.mode : "unknown";
    const at = typeof raw.at === "string" ? raw.at : "";
    const detail = typeof raw.detail === "string" ? redactText(raw.detail, secret) : "";
    return { status, mode, at, detail };
  } catch {
    return null;
  }
}

/** connecting = 进程在跑但还没连上 Cloudflare 边缘（黄灯，不是故障） */
export type ComponentState = "up" | "down" | "connecting" | "unavailable" | "unconfigured";

export interface ComponentStatus {
  state: ComponentState;
  label: string;
  detail?: string;
}

/** 隧道状态：合成灯 + 激活渠道 + 公网地址 + 进程详情（pid、退出码、错误尾行） */
export interface TunnelStatus extends ComponentStatus {
  /** 当前激活的单通道模式 */
  mode: TunnelMode;
  /** 是否为临时域名（重启后会变） */
  ephemeral?: boolean;
  /** 公网地址（随激活渠道决定） */
  url?: string;
  /** 命名隧道进程详情；未配置 tunnel 段时没有这块 */
  process?: TunnelProcessInfo;
  /** 临时隧道运行态 */
  quick?: QuickTunnelInfo;
  /** Tailscale Funnel 检测与运行态 */
  tailscale?: TailscaleInfo;
}

/** 执行器状态：真握手——临时起一个执行器进程发 ping，回得来才算在线，不做假绿灯 */
export async function executorStatus(): Promise<ComponentStatus> {
  const probe = await probeExecutorHandshake();
  return probe.ok
    ? { state: "up", label: "在线", detail: "ping 往返正常" }
    : { state: "down", label: "异常", detail: probe.detail };
}

export interface ProbeResult {
  /** 只有 HTTP 200 算可达：404 说明 ingress 指错地方，502 说明隧道后的服务挂了 */
  ok: boolean;
  status?: number;
  error?: string;
  /** 往返耗时：手动探测时展示链路快慢，也是「2 秒超时为什么不够」的证据 */
  ms?: number;
}

/**
 * 公网可达性探测：打隧道公网地址下的指定路径，默认 /health。
 * 只用于手动「检测可达性」——它绕经系统代理，往返实测能到 2-3 秒，
 * 拿来驱动状态灯就是抖动来源（见 docs/tunnel.md 注 2）。
 */
async function probeEndpoint(
  publicUrl: string,
  pathname = "/health",
  timeoutMs = 8000,
  probeToken?: string,
): Promise<ProbeResult> {
  const startedAt = Date.now();
  const elapsed = () => Date.now() - startedAt;
  try {
    const headers: Record<string, string> = {};
    if (probeToken) headers["X-Nexus-Probe"] = probeToken;
    const response = await fetch(`${publicUrl.replace(/\/+$/, "")}${pathname}`, {
      signal: AbortSignal.timeout(timeoutMs),
      redirect: "manual",
      ...(probeToken ? { headers } : {}),
    });
    await response.body?.cancel();
    return response.status === 200
      ? { ok: true, status: response.status, ms: elapsed() }
      : { ok: false, status: response.status, error: `HTTP ${response.status}`, ms: elapsed() };
  } catch (error) {
    // vmThreads 池里 fetch 的异常来自主 realm，跨 realm 不能 instanceof，取 cause 的 message 用鸭子判断
    const cause = (error as { cause?: { message?: unknown } }).cause;
    const message =
      cause && typeof cause === "object" && typeof cause.message === "string"
        ? cause.message
        : String((error as Error).message ?? error);
    return { ok: false, error: message, ms: elapsed() };
  }
}

/** cloudflared 默认就监听这个端口，不用改启动参数 */
export const DEFAULT_METRICS_PORT = 20241;

export interface MetricsProbe {
  ok: boolean;
  readyConnections?: number;
  error?: string;
}

/**
 * 读 cloudflared 自己的 /ready：回环请求、毫秒级、不经过系统代理。
 * 这是隧道连通性的主信号——`readyConnections > 0` 表示边缘连接真的在。
 * 用 node:http 而不是 fetch，是为了绕开 NODE_USE_ENV_PROXY（本地不该走代理）。
 */
export function probeMetrics(port: number): Promise<MetricsProbe> {
  return new Promise((resolve) => {
    const request = http.get(
      { host: "127.0.0.1", port, path: "/ready", timeout: 800 },
      (response) => {
        let body = "";
        response.setEncoding("utf8");
        response.on("data", (chunk: string) => {
          if (body.length < 4096) body += chunk;
        });
        response.on("end", () => {
          const code = response.statusCode;
          // cloudflared 的 /ready 在 readyConnections === 0 时返回 HTTP 503 + JSON；
          // 仅当 503 响应体确为含数字型 readyConnections 的 JSON 时才视为有效指标，避免误判其它服务的 503。
          if (code !== 200 && code !== 503) {
            resolve({ ok: false, error: `HTTP ${code}` });
            return;
          }
          try {
            const parsed = JSON.parse(body) as { readyConnections?: unknown };
            if (typeof parsed.readyConnections === "number") {
              resolve({ ok: true, readyConnections: parsed.readyConnections });
              return;
            }
            if (code === 200) {
              resolve({ ok: true, readyConnections: 0 });
              return;
            }
            resolve({ ok: false, error: "HTTP 503" });
          } catch {
            resolve({ ok: false, error: code === 503 ? "HTTP 503" : "metrics 返回的不是 JSON" });
          }
        });
        response.on("error", (error: Error) => resolve({ ok: false, error: error.message }));
      },
    );
    request.on("timeout", () => request.destroy(new Error("探测超时")));
    request.on("error", (error: Error) => resolve({ ok: false, error: error.message }));
  });
}

/** 手动「检测可达性」：一次性公网探测。状态灯不走它，用户可以随时点一次看链路真实往返 */
export async function probePublicTunnel(
  config: AppConfig,
  overrideUrl?: string,
  probeToken?: string,
): Promise<ProbeResult> {
  const target = (overrideUrl ?? config.tunnelUrl)?.trim();
  if (!target) return { ok: false, error: "当前没有可用的公网隧道地址" };
  return probeEndpoint(target, "/health", 8000, probeToken);
}
