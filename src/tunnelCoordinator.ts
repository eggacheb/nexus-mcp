import type { AppConfig, TunnelMode } from "./config.js";
import { effectiveTunnelMode, saveConfig as defaultSaveConfig } from "./config.js";
import { errorMessage } from "./httpHelpers.js";
import { logInfo, logWarn } from "./log.js";
import { QuickTunnelManager } from "./quickTunnel.js";
import type { QuickTunnelInfo } from "./quickTunnel.js";
import { DEFAULT_METRICS_PORT, probeMetrics } from "./status.js";
import type { TunnelStatus } from "./status.js";
import {
  detectTailscale as defaultDetectTailscale,
  disableTailscaleFunnel as defaultDisableTailscaleFunnel,
  enableTailscaleFunnel as defaultEnableTailscaleFunnel,
} from "./tailscale.js";
import type { TailscaleInfo } from "./tailscale.js";
import { resolveTunnelOptions, TunnelManager } from "./tunnel.js";
import type { TunnelManagerOptions } from "./tunnel.js";

const TAILSCALE_CACHE_TTL_MS = 3_000;

export interface TunnelStartResult {
  started?: boolean;
  pid?: number;
  reason?: string;
  active?: boolean;
  /** 渠道启动后需要持久化回写到 config.tailscaleUrl 的固定域名 */
  tailscaleUrl?: string;
}

export interface TunnelAdapter {
  readonly mode: Exclude<TunnelMode, "none">;
  isConfigured(): boolean;
  start(localPort: number, config: AppConfig): Promise<TunnelStartResult>;
  stop(): Promise<void>;
  status(localPort: number, config: AppConfig): Promise<TunnelStatus>;
  currentUrl(config: AppConfig): string | undefined;
  /** 仅在当前渠道确实处于公网可访问活跃态时返回地址（如 Tailscale 仅在 funnelActive=true 时返回） */
  activeMediaUrl?(config: AppConfig): string | undefined;
  dynamicUrls(): string[];
  reloadConfig?(config: AppConfig): Promise<void>;
  shutdown(includeTunnel: boolean): Promise<void>;
}

export interface NamedAdapterContract extends TunnelAdapter {
  reloadConfig?(config: AppConfig): Promise<void>;
}

export interface QuickAdapterContract extends TunnelAdapter {
  isRunning?(): boolean;
  quickInfo?(): QuickTunnelInfo;
}

export interface TailscaleAdapterContract extends TunnelAdapter {
  detect?(localPort: number): Promise<TailscaleInfo>;
}

/** 400 类请求错误标记（不依赖跨 realm instanceof） */
export function isTunnelBadRequestError(error: unknown): boolean {
  return typeof error === "object" && error !== null && (error as { badRequest?: unknown }).badRequest === true;
}

function badRequestError(message: string): Error & { badRequest: true } {
  const err = new Error(message) as Error & { badRequest: true };
  err.badRequest = true;
  return err;
}

export interface NamedAdapterDeps {
  createManager?: (options: TunnelManagerOptions) => TunnelManager;
  probeMetrics?: typeof probeMetrics;
}

export class NamedTunnelAdapter implements NamedAdapterContract {
  readonly mode = "named" as const;
  private manager: TunnelManager | undefined;
  private readonly createManagerFn: (options: TunnelManagerOptions) => TunnelManager;
  private readonly probeMetricsFn: typeof probeMetrics;

  constructor(config: AppConfig, initialManager?: TunnelManager, deps: NamedAdapterDeps = {}) {
    this.createManagerFn = deps.createManager ?? ((opts) => new TunnelManager(opts));
    this.probeMetricsFn = deps.probeMetrics ?? probeMetrics;
    if (initialManager) {
      this.manager = initialManager;
    } else {
      const options = resolveTunnelOptions(config);
      this.manager = options ? this.createManagerFn(options) : undefined;
    }
  }

  isConfigured(): boolean {
    return Boolean(this.manager);
  }

  private requireManager(): TunnelManager {
    if (!this.manager) {
      throw badRequestError("未启用隧道管理（config.json 里没有 tunnel 段）");
    }
    return this.manager;
  }

  async start(): Promise<TunnelStartResult> {
    return this.requireManager().start();
  }

  async stop(): Promise<void> {
    await this.requireManager().stop();
  }

  async reloadConfig(config: AppConfig): Promise<void> {
    const options = resolveTunnelOptions(config);
    if (!options) {
      if (this.manager) {
        await this.manager.stopManaged();
        this.manager = undefined;
      }
      return;
    }
    if (this.manager) {
      await this.manager.syncOptions(options);
    } else {
      this.manager = this.createManagerFn(options);
    }
  }

  async shutdown(includeTunnel: boolean): Promise<void> {
    if (!this.manager) return;
    if (includeTunnel) {
      await this.manager.stop();
    } else {
      this.manager.cancelPendingRestart();
    }
  }

  currentUrl(config: AppConfig): string | undefined {
    return config.tunnelUrl?.trim() || undefined;
  }

  dynamicUrls(): string[] {
    return [];
  }

  async status(_localPort: number, config: AppConfig): Promise<TunnelStatus> {
    const namedUrl = this.currentUrl(config);
    const base = namedUrl ? { url: namedUrl } : {};

    if (!this.manager) {
      // 没有 tunnel 段就拿不到本地就绪连接，只能承认「验不了」。
      // 不退回公网往返：那条路绕代理、会抖，拿来点灯就是假红。
      return {
        mode: "named",
        ...base,
        state: "unconfigured",
        label: "未启用管理",
        detail: "config.json 加 tunnel 段，面板才能在这里验证隧道连通性",
      };
    }

    const proc = await this.manager.status();
    const withProcess = { mode: "named" as const, ...base, process: proc };

    if (proc.exeMissing) {
      return { ...withProcess, state: "unavailable", label: "不可用", detail: `找不到 cloudflared：${proc.cloudflaredPath}` };
    }
    if (proc.configMissing) {
      return { ...withProcess, state: "unavailable", label: "不可用", detail: `找不到隧道配置：${proc.configPath}` };
    }

    const metricsPort = config.tunnel?.metricsPort ?? DEFAULT_METRICS_PORT;
    const metrics = await this.probeMetricsFn(metricsPort);

    if (metrics.ok) {
      const connections = metrics.readyConnections ?? 0;
      if (connections > 0) {
        return {
          ...withProcess,
          state: "up",
          label: "在线",
          detail: `${connections} 条就绪连接`,
        };
      }
      return {
        ...withProcess,
        state: "connecting",
        label: "连接中",
        detail: `cloudflared 在跑，还没连上 Cloudflare 边缘（metrics :${metricsPort}）`,
      };
    }

    if (!proc.running) {
      const parts = ["未运行"];
      if (proc.exitCode !== undefined) parts.push(`退出码 ${proc.exitCode}`);
      if (proc.autoRestarting) parts.push("稍后自动重启");
      return { ...withProcess, state: "down", label: "离线", detail: parts.join("，") };
    }

    return {
      ...withProcess,
      state: "connecting",
      label: "运行中",
      detail: `进程在跑（metrics :${metricsPort} 不通，未验证边缘连接）`,
    };
  }
}

export class QuickTunnelAdapter implements QuickAdapterContract {
  readonly mode = "quick" as const;

  constructor(private readonly quick: QuickTunnelManager = new QuickTunnelManager()) {}

  isConfigured(): boolean {
    return true;
  }

  isRunning(): boolean {
    return this.quick.isRunning();
  }

  quickInfo(): QuickTunnelInfo {
    return this.quick.status();
  }

  async start(localPort: number, config: AppConfig): Promise<TunnelStartResult> {
    const info = await this.quick.start(localPort, config);
    return { started: info.running, pid: info.pid };
  }

  async stop(): Promise<void> {
    await this.quick.stop();
  }

  async shutdown(): Promise<void> {
    await this.quick.stop();
  }

  currentUrl(): string | undefined {
    return this.quick.currentUrl();
  }

  dynamicUrls(): string[] {
    const url = this.quick.currentUrl();
    return url ? [url] : [];
  }

  async status(): Promise<TunnelStatus> {
    const q = this.quick.status();
    const base = { mode: "quick" as const, ephemeral: true, quick: q };
    if (q.downloading) {
      return {
        ...base,
        state: "connecting",
        label: "下载中",
        detail: "正在按需下载并校验 cloudflared…",
      };
    }
    if (q.running && q.url) {
      return {
        ...base,
        url: q.url,
        state: "up",
        label: "临时在线",
        detail: "临时域名，重启后会变更",
      };
    }
    if (q.running) {
      return {
        ...base,
        state: "connecting",
        label: "连接中",
        detail: "正在向 Cloudflare 申请临时域名…",
      };
    }
    return {
      ...base,
      state: "down",
      label: "已停止",
      detail: q.error ?? "临时隧道未运行",
    };
  }
}

export interface TailscaleAdapterDeps {
  detect?: (localPort: number) => Promise<TailscaleInfo>;
  enable?: (localPort: number) => Promise<TailscaleInfo>;
  disable?: () => Promise<void>;
  now?: () => number;
}

export class TailscaleTunnelAdapter implements TailscaleAdapterContract {
  readonly mode = "tailscale" as const;
  private readonly detectFn: (localPort: number) => Promise<TailscaleInfo>;
  private readonly enableFn: (localPort: number) => Promise<TailscaleInfo>;
  private readonly disableFn: () => Promise<void>;
  private readonly now: () => number;
  private cached: TailscaleInfo | undefined;
  private cachedAt = 0;
  private generation = 0;
  private inFlightDetect: Promise<TailscaleInfo> | undefined;

  constructor(deps: TailscaleAdapterDeps = {}) {
    this.detectFn = deps.detect ?? defaultDetectTailscale;
    this.enableFn = deps.enable ?? defaultEnableTailscaleFunnel;
    this.disableFn = deps.disable ?? defaultDisableTailscaleFunnel;
    this.now = deps.now ?? Date.now;
  }

  isConfigured(): boolean {
    return true;
  }

  async detect(localPort: number): Promise<TailscaleInfo> {
    if (this.inFlightDetect) {
      return this.inFlightDetect;
    }
    const gen = this.generation;
    const task = this.detectFn(localPort)
      .then((info) => {
        if (gen === this.generation) {
          this.cached = info;
          this.cachedAt = this.now();
        }
        return info;
      })
      .finally(() => {
        if (this.inFlightDetect === task) {
          this.inFlightDetect = undefined;
        }
      });
    this.inFlightDetect = task;
    return task;
  }

  async start(localPort: number): Promise<TunnelStartResult> {
    const ts = await this.enableFn(localPort);
    this.generation += 1;
    this.inFlightDetect = undefined;
    this.cached = ts;
    this.cachedAt = this.now();
    return {
      started: ts.funnelActive,
      active: ts.funnelActive,
      ...(ts.funnelActive && ts.url ? { tailscaleUrl: ts.url } : {}),
    };
  }

  async stop(): Promise<void> {
    await this.disableFn();
    this.generation += 1;
    this.inFlightDetect = undefined;
    this.cached = undefined;
    this.cachedAt = 0;
  }

  async shutdown(): Promise<void> {
    // Tailscale Funnel 由本机后台守护管理，服务退出时不主动关闭
  }

  currentUrl(config: AppConfig): string | undefined {
    return this.cached?.url || config.tailscaleUrl?.trim() || undefined;
  }

  activeMediaUrl(config: AppConfig): string | undefined {
    if (!this.cached?.funnelActive) return undefined;
    return this.cached.url || config.tailscaleUrl?.trim() || undefined;
  }

  dynamicUrls(): string[] {
    return this.cached?.url ? [this.cached.url] : [];
  }

  async status(localPort: number, config: AppConfig): Promise<TunnelStatus> {
    if (!this.cached || (!this.cached.approvalUrl && this.now() - this.cachedAt > TAILSCALE_CACHE_TTL_MS)) {
      await this.detect(localPort);
    }
    const ts = this.cached;
    const tsUrl = this.currentUrl(config);
    if (ts?.approvalUrl) {
      return {
        mode: "tailscale",
        ...(tsUrl ? { url: tsUrl } : {}),
        tailscale: ts,
        state: "connecting",
        label: "待授权",
        detail: "请先在 Tailscale 后台点一下启用 Funnel，再点「启动隧道」",
      };
    }
    if (ts && !ts.installed) {
      return {
        mode: "tailscale",
        tailscale: ts,
        state: "unavailable",
        label: "未安装",
        detail: "未检测到 Tailscale，请先安装并登录客户端",
      };
    }
    if (ts && !ts.loggedIn) {
      return {
        mode: "tailscale",
        tailscale: ts,
        state: "unavailable",
        label: "未登录",
        detail: ts.error ?? "Tailscale 客户端尚未登录",
      };
    }
    if (ts?.funnelActive && tsUrl) {
      return {
        mode: "tailscale",
        url: tsUrl,
        tailscale: ts,
        state: "up",
        label: "Funnel 在线",
        detail: "Tailscale Funnel 固定域名",
      };
    }
    return {
      mode: "tailscale",
      ...(tsUrl ? { url: tsUrl } : {}),
      ...(ts ? { tailscale: ts } : {}),
      state: "down",
      label: "未开启",
      detail: ts?.error ?? "Tailscale Funnel 未开启，点「启动隧道」一键启用",
    };
  }
}

export interface TunnelCoordinatorOptions {
  config: AppConfig;
  getLocalPort: () => number;
  onPublicUrlsChange: (urls: string[]) => void;
  saveConfig?: (config: AppConfig) => void;
  adapters?: {
    named: NamedAdapterContract;
    quick: QuickAdapterContract;
    tailscale: TailscaleAdapterContract;
  };
}

export class TunnelCoordinator {
  private config: AppConfig;
  private readonly getLocalPort: () => number;
  private readonly onPublicUrlsChange: (urls: string[]) => void;
  private readonly saveConfigFn: (config: AppConfig) => void;
  private readonly adapters: {
    named: NamedAdapterContract;
    quick: QuickAdapterContract;
    tailscale: TailscaleAdapterContract;
  };
  private opQueue: Promise<unknown> = Promise.resolve();

  constructor(options: TunnelCoordinatorOptions) {
    this.config = options.config;
    this.getLocalPort = options.getLocalPort;
    this.onPublicUrlsChange = options.onPublicUrlsChange;
    this.saveConfigFn = options.saveConfig ?? defaultSaveConfig;
    this.adapters = options.adapters ?? {
      named: new NamedTunnelAdapter(options.config),
      quick: new QuickTunnelAdapter(),
      tailscale: new TailscaleTunnelAdapter(),
    };
  }

  /** 将所有异步写操作（切换、启停、重载、关停）串行化，防止并发破坏单通道互斥不变量 */
  private serialize<T>(fn: () => Promise<T>): Promise<T> {
    const run = this.opQueue.then(fn, fn);
    this.opQueue = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  activeMode(): TunnelMode {
    return effectiveTunnelMode(this.config);
  }

  isEphemeral(): boolean {
    return this.activeMode() === "quick";
  }

  activePublicUrl(): string {
    const mode = effectiveTunnelMode(this.config);
    if (mode === "none") return this.config.tunnelUrl?.trim() ?? "";
    return this.adapters[mode].currentUrl(this.config) ?? "";
  }

  /** 单一活跃公网隧道地址（供临时媒体链签发使用，与 Host 白名单集合解耦；严禁写服务日志） */
  activeMediaUrl(): string | undefined {
    const mode = effectiveTunnelMode(this.config);
    if (mode === "none") {
      return this.config.tunnelUrl?.trim() || undefined;
    }
    const adapter = this.adapters[mode];
    if (adapter.activeMediaUrl) {
      return adapter.activeMediaUrl(this.config);
    }
    return adapter.currentUrl(this.config);
  }

  private syncPublicUrls(): void {
    const urls: string[] = [];
    for (const adapter of Object.values(this.adapters)) {
      urls.push(...adapter.dynamicUrls());
    }
    this.onPublicUrlsChange(urls);
  }

  async switchMode(nextMode: TunnelMode): Promise<{ from: TunnelMode; to: TunnelMode }> {
    return this.serialize(async () => {
      const activeMode = effectiveTunnelMode(this.config);
      if (nextMode !== "none" && !this.adapters[nextMode].isConfigured()) {
        throw badRequestError(
          nextMode === "named"
            ? "未启用命名隧道（config.json 里没有 tunnel 段）"
            : `隧道渠道 ${nextMode} 未配置`,
        );
      }

      try {
        // 单通道互斥：切往新渠道前先停旧渠道
        if (activeMode !== nextMode) {
          if (activeMode !== "none") {
            const current = this.adapters[activeMode];
            if (current.isConfigured()) {
              await current.stop();
            }
          }
          if (activeMode !== "quick" && this.adapters.quick.isRunning?.()) {
            await this.adapters.quick.stop();
          }
        }

        if (nextMode !== "none") {
          const result = await this.adapters[nextMode].start(this.getLocalPort(), this.config);
          if (result.tailscaleUrl) {
            this.config.tailscaleUrl = result.tailscaleUrl;
          }
        }

        this.config.tunnelMode = nextMode;
        this.saveConfigFn(this.config);
        return { from: activeMode, to: nextMode };
      } finally {
        this.syncPublicUrls();
      }
    });
  }

  async start(): Promise<TunnelStartResult> {
    return this.serialize(async () => {
      const mode = effectiveTunnelMode(this.config);
      if (mode === "none") {
        throw badRequestError("当前未启用隧道管理（请先选择一种隧道渠道）");
      }
      try {
        const result = await this.adapters[mode].start(this.getLocalPort(), this.config);
        if (result.tailscaleUrl && result.tailscaleUrl !== this.config.tailscaleUrl) {
          this.config.tailscaleUrl = result.tailscaleUrl;
          this.saveConfigFn(this.config);
        }
        return result;
      } finally {
        this.syncPublicUrls();
      }
    });
  }

  async stop(): Promise<void> {
    return this.serialize(async () => {
      const mode = effectiveTunnelMode(this.config);
      if (mode === "none") {
        throw badRequestError("当前未启用隧道管理（请先选择一种隧道渠道）");
      }
      try {
        await this.adapters[mode].stop();
      } finally {
        this.syncPublicUrls();
      }
    });
  }

  async reloadConfig(nextConfig: AppConfig = this.config): Promise<void> {
    return this.serialize(async () => {
      this.config = nextConfig;
      try {
        for (const adapter of Object.values(this.adapters)) {
          await adapter.reloadConfig?.(nextConfig);
        }
      } finally {
        this.syncPublicUrls();
      }
    });
  }

  async status(): Promise<TunnelStatus> {
    const mode = effectiveTunnelMode(this.config);
    if (mode === "none") {
      this.syncPublicUrls();
      const namedUrl = this.config.tunnelUrl?.trim() || undefined;
      const quickInfo = this.adapters.quick.quickInfo?.();
      return {
        mode,
        ...(namedUrl ? { url: namedUrl } : {}),
        ...(quickInfo ? { quick: quickInfo } : {}),
        state: "unconfigured",
        label: namedUrl ? "未启用管理" : "未开启",
        detail: namedUrl
          ? "config.json 加 tunnel 段或切换上方渠道，面板才能管理并验证隧道连通性"
          : "当前仅本机可访问，可在下方选择一种公网隧道渠道一键开启",
      };
    }

    const result = await this.adapters[mode].status(this.getLocalPort(), this.config);
    this.syncPublicUrls();
    if (mode === "named") {
      const quickInfo = this.adapters.quick.quickInfo?.();
      if (quickInfo && !result.quick) {
        return { ...result, quick: quickInfo };
      }
    }
    return result;
  }

  async detectTailscale(): Promise<TailscaleInfo> {
    const adapter = this.adapters.tailscale;
    if (!adapter.detect) {
      throw badRequestError("当前 Tailscale 适配器不支持环境探测");
    }
    const info = await adapter.detect(this.getLocalPort());
    this.syncPublicUrls();
    return info;
  }

  async autoStartIfConfigured(): Promise<void> {
    return this.serialize(async () => {
      if (
        effectiveTunnelMode(this.config) === "named" &&
        this.adapters.named.isConfigured() &&
        this.config.tunnel?.autoStart !== false
      ) {
        try {
          const result = await this.adapters.named.start(this.getLocalPort(), this.config);
          logInfo("tunnel.autostart", {
            started: result.started,
            pid: result.pid,
            reason: result.reason,
          });
        } catch (error) {
          logWarn("tunnel.autostart_failed", { err: errorMessage(error) });
        } finally {
          this.syncPublicUrls();
        }
      }
    });
  }

  async shutdown(includeTunnel: boolean): Promise<void> {
    return this.serialize(async () => {
      for (const adapter of Object.values(this.adapters)) {
        await adapter.shutdown(includeTunnel).catch((error: unknown) => {
          logWarn("tunnel.shutdown_error", {
            mode: adapter.mode,
            err: errorMessage(error),
          });
        });
      }
    });
  }
}
