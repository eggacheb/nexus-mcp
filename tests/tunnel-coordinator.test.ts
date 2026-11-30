import { describe, expect, it } from "vitest";
import type { AppConfig } from "../src/config.js";
import type { TunnelStatus } from "../src/status.js";
import {
  isTunnelBadRequestError,
  NamedTunnelAdapter,
  QuickTunnelAdapter,
  TailscaleTunnelAdapter,
  TunnelCoordinator,
} from "../src/tunnelCoordinator.js";
import type { QuickTunnelInfo, QuickTunnelManager } from "../src/quickTunnel.js";
import type { TailscaleInfo } from "../src/tailscale.js";
import type { TunnelAdapter, TunnelStartResult } from "../src/tunnelCoordinator.js";
import type { TunnelManager, TunnelManagerOptions } from "../src/tunnel.js";

function makeConfig(overrides: Partial<AppConfig> = {}): AppConfig {
  return {
    root: ".",
    transport: "http",
    port: 8787,
    panelPort: 8788,
    token: "secret-token",
    ingressMode: "google",
    shell: "git-bash",
    defaultTimeoutMs: 45_000,
    maxOutputBytes: 65_536,
    logLevel: "error",
    commandPolicy: { allow: [], deny: [], onUnmatched: "deny" },
    ...overrides,
  };
}

class StubAdapter implements TunnelAdapter {
  readonly events: string[];
  running = false;
  configured = true;
  url?: string;
  reloads = 0;

  constructor(
    public readonly mode: "named" | "quick" | "tailscale",
    sharedEvents?: string[],
  ) {
    this.events = sharedEvents ?? [];
  }

  isConfigured(): boolean {
    return this.configured;
  }

  isRunning(): boolean {
    return this.running;
  }

  async start(): Promise<TunnelStartResult> {
    this.events.push(`start:${this.mode}`);
    this.running = true;
    if (this.mode === "quick") this.url = "https://demo-123.trycloudflare.com";
    if (this.mode === "tailscale") this.url = "https://box.tailnet.ts.net";
    return { started: true, pid: 1001 };
  }

  async stop(): Promise<void> {
    this.events.push(`stop:${this.mode}`);
    this.running = false;
    if (this.mode === "quick" || this.mode === "tailscale") this.url = undefined;
  }

  async detect() {
    this.events.push(`detect:${this.mode}`);
    this.url = "https://detected.tailnet.ts.net";
    return {
      installed: true,
      loggedIn: true,
      funnelActive: true,
      url: this.url,
    };
  }

  async status(_localPort: number, config: AppConfig): Promise<TunnelStatus> {
    return {
      mode: this.mode,
      state: this.running ? "up" : "down",
      label: this.running ? "在线" : "离线",
      url: this.currentUrl(config),
    };
  }

  currentUrl(config: AppConfig): string | undefined {
    if (this.mode === "named") return config.tunnelUrl;
    return this.url;
  }

  dynamicUrls(): string[] {
    return this.url && this.mode !== "named" ? [this.url] : [];
  }

  async reloadConfig(): Promise<void> {
    this.reloads += 1;
    this.events.push(`reload:${this.mode}`);
  }

  async shutdown(includeTunnel: boolean): Promise<void> {
    this.events.push(`shutdown:${this.mode}:${includeTunnel}`);
    if (includeTunnel || this.mode === "quick") {
      this.running = false;
    }
  }
}

describe("TunnelCoordinator 纯内存单测", () => {
  it("四态单通道互斥切换：切往新渠道前先停旧渠道，并同步动态公网域名与配置", async () => {
    const config = makeConfig({ tunnelUrl: "https://named.example.com" });
    const order: string[] = [];
    const named = new StubAdapter("named", order);
    const quick = new StubAdapter("quick", order);
    const tailscale = new StubAdapter("tailscale", order);

    const syncedUrls: string[][] = [];
    let savedCount = 0;

    const coordinator = new TunnelCoordinator({
      config,
      getLocalPort: () => 8787,
      onPublicUrlsChange: (urls) => syncedUrls.push([...urls]),
      saveConfig: () => {
        savedCount += 1;
      },
      adapters: { named, quick, tailscale },
    });

    // 1) none -> quick
    await coordinator.switchMode("quick");
    expect(config.tunnelMode).toBe("quick");
    expect(coordinator.activePublicUrl()).toBe("https://demo-123.trycloudflare.com");
    expect(syncedUrls.at(-1)).toEqual(["https://demo-123.trycloudflare.com"]);

    // 2) quick -> tailscale（先停 quick 再启 tailscale）
    await coordinator.switchMode("tailscale");
    expect(order.slice(-2)).toEqual(["stop:quick", "start:tailscale"]);
    expect(coordinator.activePublicUrl()).toBe("https://box.tailnet.ts.net");
    expect(syncedUrls.at(-1)).toEqual(["https://box.tailnet.ts.net"]);

    // 3) tailscale -> named（先停 tailscale 再启 named，清空动态域名且不覆盖原有 tunnelUrl）
    await coordinator.switchMode("named");
    expect(order.slice(-2)).toEqual(["stop:tailscale", "start:named"]);
    expect(coordinator.activePublicUrl()).toBe("https://named.example.com");
    expect(syncedUrls.at(-1)).toEqual([]);

    // 4) named -> none（停旧不启新）
    await coordinator.switchMode("none");
    expect(order.at(-1)).toBe("stop:named");
    expect(named.running).toBe(false);
    expect(syncedUrls.at(-1)).toEqual([]);
    expect(savedCount).toBe(4);

    // 5) reloadConfig 同步调用所有 adapter
    await coordinator.reloadConfig(config);
    expect(named.reloads).toBe(1);
    expect(quick.reloads).toBe(1);
    expect(tailscale.reloads).toBe(1);
  });

  it("未配置命名隧道时拒绝切到 named（400 错误标记），不误停当前渠道也不写盘", async () => {
    const config = makeConfig({ tunnelMode: "quick" });
    const named = new StubAdapter("named");
    named.configured = false;
    const quick = new StubAdapter("quick");
    quick.running = true;
    const tailscale = new StubAdapter("tailscale");
    let savedCount = 0;

    const coordinator = new TunnelCoordinator({
      config,
      getLocalPort: () => 8787,
      onPublicUrlsChange: () => undefined,
      saveConfig: () => {
        savedCount += 1;
      },
      adapters: { named, quick, tailscale },
    });

    let caught: unknown;
    try {
      await coordinator.switchMode("named");
    } catch (err) {
      caught = err;
    }
    expect((caught as Error).message).toMatch(/未启用命名隧道/);
    expect(isTunnelBadRequestError(caught)).toBe(true);
    expect(config.tunnelMode).toBe("quick");
    expect(quick.running).toBe(true);
    expect(savedCount).toBe(0);
  });

  it("覆盖 mode=none 拒绝 stop、autoStartIfConfigured 开关与 detectTailscale 域名同步", async () => {
    const config = makeConfig({ tunnelMode: "none" });
    const named = new StubAdapter("named");
    const quick = new StubAdapter("quick");
    const tailscale = new StubAdapter("tailscale");
    const syncedUrls: string[][] = [];

    const coordinator = new TunnelCoordinator({
      config,
      getLocalPort: () => 8787,
      onPublicUrlsChange: (urls) => syncedUrls.push([...urls]),
      saveConfig: () => undefined,
      adapters: { named, quick, tailscale },
    });

    let startErr: unknown;
    try {
      await coordinator.start();
    } catch (err) {
      startErr = err;
    }
    expect(isTunnelBadRequestError(startErr)).toBe(true);

    let stopErr: unknown;
    try {
      await coordinator.stop();
    } catch (err) {
      stopErr = err;
    }
    expect(isTunnelBadRequestError(stopErr)).toBe(true);

    // autoStartIfConfigured 在非 named 或 autoStart=false 时不启动，开启后才启动
    await coordinator.autoStartIfConfigured();
    expect(named.running).toBe(false);

    config.tunnelMode = "named";
    config.tunnel = { autoStart: false };
    await coordinator.autoStartIfConfigured();
    expect(named.running).toBe(false);

    config.tunnel = { autoStart: true };
    await coordinator.autoStartIfConfigured();
    expect(named.running).toBe(true);

    // detectTailscale 调用 adapter.detect 并同步动态公网域名
    const info = await coordinator.detectTailscale();
    expect(info.url).toBe("https://detected.tailnet.ts.net");
    expect(syncedUrls.at(-1)).toEqual(["https://detected.tailnet.ts.net"]);
  });

  it("Tailscale 3 秒探测缓存生效且 approvalUrl 待授权状态不被轮询覆盖", async () => {
    let now = 1_700_000_000_000;
    let detectCalls = 0;
    const config = makeConfig({ tunnelMode: "tailscale" });

    const tsAdapter = new TailscaleTunnelAdapter({
      now: () => now,
      detect: async () => {
        detectCalls += 1;
        return {
          installed: true,
          loggedIn: true,
          funnelActive: false,
          url: "https://box.tailnet.ts.net",
        };
      },
      enable: async () => ({
        installed: true,
        loggedIn: true,
        funnelActive: false,
        url: "https://box.tailnet.ts.net",
        approvalUrl: "https://login.tailscale.com/f/funnel?node=abc",
      }),
      disable: async () => undefined,
    });

    const coordinator = new TunnelCoordinator({
      config,
      getLocalPort: () => 8787,
      onPublicUrlsChange: () => undefined,
      saveConfig: () => undefined,
      adapters: {
        named: new StubAdapter("named"),
        quick: new StubAdapter("quick"),
        tailscale: tsAdapter,
      },
    });

    // 首次 status 触发探测
    await coordinator.status();
    expect(detectCalls).toBe(1);

    // 3 秒内再次 status 命中缓存，不重复探测
    now += 2_000;
    await coordinator.status();
    expect(detectCalls).toBe(1);

    // 超过 3 秒后再次探测
    now += 2_000;
    await coordinator.status();
    expect(detectCalls).toBe(2);

    // start() 返回 approvalUrl 后，即使超过 3 秒，status() 也不覆写 approvalUrl
    await coordinator.start();
    now += 10_000;
    const waiting = await coordinator.status();
    expect(detectCalls).toBe(2);
    expect(waiting.state).toBe("connecting");
    expect(waiting.tailscale?.approvalUrl).toBe("https://login.tailscale.com/f/funnel?node=abc");
  });

  it("shutdown(includeTunnel=false) 绝不停止命名隧道，shutdown(includeTunnel=true) 全停", async () => {
    const config = makeConfig({ tunnelMode: "named", tunnelUrl: "https://named.example.com" });
    const named = new StubAdapter("named");
    const quick = new StubAdapter("quick");
    const tailscale = new StubAdapter("tailscale");
    named.running = true;
    quick.running = true;

    const coordinator = new TunnelCoordinator({
      config,
      getLocalPort: () => 8787,
      onPublicUrlsChange: () => undefined,
      saveConfig: () => undefined,
      adapters: { named, quick, tailscale },
    });

    await coordinator.shutdown(false);
    expect(named.events).toContain("shutdown:named:false");
    expect(named.running).toBe(true);
    expect(quick.running).toBe(false);

    await coordinator.shutdown(true);
    expect(named.events).toContain("shutdown:named:true");
    expect(named.running).toBe(false);
  });

  it("NamedTunnelAdapter.reloadConfig 同步更新选项、删除 tunnel 段时回收旧受管隧道并在重新配置后重建", async () => {
    const events: string[] = [];
    const createdOptions: TunnelManagerOptions[] = [];
    const fakeManager = {
      syncOptions: async (opts: TunnelManagerOptions) => {
        events.push(`sync:${opts.configPath}`);
      },
      stopManaged: async () => {
        events.push("stopManaged");
      },
      cancelPendingRestart: () => undefined,
      stop: async () => undefined,
    } as unknown as TunnelManager;

    const config = makeConfig({
      tunnel: { cloudflaredPath: "/fake/cloudflared", configPath: "/fake/a.yml" },
    });
    const adapter = new NamedTunnelAdapter(config, fakeManager, {
      createManager: (opts) => {
        createdOptions.push(opts);
        return {
          status: async () => ({
            running: false,
            managed: false,
            autoRestarting: false,
            cloudflaredPath: opts.cloudflaredPath,
            configPath: opts.configPath,
            exeMissing: false,
            configMissing: false,
          }),
          cancelPendingRestart: () => undefined,
          stop: async () => undefined,
        } as unknown as TunnelManager;
      },
      probeMetrics: async () => ({ ok: false }),
    });
    expect(adapter.isConfigured()).toBe(true);

    // 1) 更新 tunnel 配置 -> 调用现有受管实例 syncOptions
    config.tunnel = { cloudflaredPath: "/fake/cloudflared", configPath: "/fake/b.yml" };
    await adapter.reloadConfig(config);
    expect(events).toEqual(["sync:/fake/b.yml"]);
    expect(adapter.isConfigured()).toBe(true);

    // 2) 删除 tunnel 段 -> 回收旧受管隧道并置空
    delete config.tunnel;
    await adapter.reloadConfig(config);
    expect(events).toEqual(["sync:/fake/b.yml", "stopManaged"]);
    expect(adapter.isConfigured()).toBe(false);

    // 3) 再次加上 tunnel 段 -> 重新构建管理器并使用最新 configPath（纯内存桩，不拉起宿主机进程）
    config.tunnel = { cloudflaredPath: "/fake/cloudflared", configPath: "/fake/c.yml" };
    await adapter.reloadConfig(config);
    expect(adapter.isConfigured()).toBe(true);
    expect(createdOptions.at(-1)?.configPath).toBe("/fake/c.yml");
    const rebuiltStatus = await adapter.status(8787, config);
    expect(rebuiltStatus.process?.configPath).toBe("/fake/c.yml");
  });

  it("NamedTunnelAdapter.shutdown(false) 仅取消自动重启绝不停隧道，shutdown(true) 停止隧道", async () => {
    const events: string[] = [];
    const fakeManager = {
      cancelPendingRestart: () => {
        events.push("cancelPendingRestart");
      },
      stop: async () => {
        events.push("stop");
      },
    } as unknown as TunnelManager;

    const config = makeConfig({
      tunnelMode: "named",
      tunnel: { cloudflaredPath: "/fake/cloudflared", configPath: "/fake/a.yml" },
    });
    const adapter = new NamedTunnelAdapter(config, fakeManager);

    await adapter.shutdown(false);
    expect(events).toEqual(["cancelPendingRestart"]);

    await adapter.shutdown(true);
    expect(events).toEqual(["cancelPendingRestart", "stop"]);
  });

  it("TunnelCoordinator.reloadConfig 传入新 AppConfig 对象时同步更新内部配置引用", async () => {
    const oldConfig = makeConfig({ tunnelMode: "named", tunnelUrl: "https://old.example.com" });
    const coordinator = new TunnelCoordinator({
      config: oldConfig,
      getLocalPort: () => 8787,
      onPublicUrlsChange: () => undefined,
      saveConfig: () => undefined,
      adapters: {
        named: new StubAdapter("named"),
        quick: new StubAdapter("quick"),
        tailscale: new StubAdapter("tailscale"),
      },
    });

    expect(coordinator.activePublicUrl()).toBe("https://old.example.com");

    const nextConfig = makeConfig({ tunnelMode: "named", tunnelUrl: "https://new.example.com" });
    await coordinator.reloadConfig(nextConfig);
    expect(coordinator.activePublicUrl()).toBe("https://new.example.com");
  });

  it("switchMode 停旧后若新渠道 start() 抛错，仍同步清空过期动态公网域名且不脏写配置", async () => {
    const config = makeConfig();
    const named = new StubAdapter("named");
    const quick = new StubAdapter("quick");
    const tailscale = new StubAdapter("tailscale");
    tailscale.start = async () => {
      throw new Error("tailscale not logged in");
    };
    const syncedUrls: string[][] = [];
    let savedCount = 0;

    const coordinator = new TunnelCoordinator({
      config,
      getLocalPort: () => 8787,
      onPublicUrlsChange: (urls) => syncedUrls.push([...urls]),
      saveConfig: () => {
        savedCount += 1;
      },
      adapters: { named, quick, tailscale },
    });

    await coordinator.switchMode("quick");
    expect(syncedUrls.at(-1)).toEqual(["https://demo-123.trycloudflare.com"]);
    expect(savedCount).toBe(1);

    await expect(coordinator.switchMode("tailscale")).rejects.toThrow(/tailscale not logged in/);
    expect(quick.running).toBe(false);
    expect(config.tunnelMode).toBe("quick");
    expect(savedCount).toBe(1);
    expect(syncedUrls.at(-1)).toEqual([]);
  });

  it("TailscaleTunnelAdapter.status() 在注入时钟从 0 起步时仍执行首次与 stop 后探测", async () => {
    let now = 0;
    let detectCalls = 0;
    const config = makeConfig({ tunnelMode: "tailscale" });
    const tsAdapter = new TailscaleTunnelAdapter({
      now: () => now,
      detect: async () => {
        detectCalls += 1;
        return {
          installed: true,
          loggedIn: true,
          funnelActive: true,
          url: "https://zero-clock.tailnet.ts.net",
        };
      },
      enable: async () => ({
        installed: true,
        loggedIn: true,
        funnelActive: true,
        url: "https://zero-clock.tailnet.ts.net",
      }),
      disable: async () => undefined,
    });

    const first = await tsAdapter.status(8787, config);
    expect(detectCalls).toBe(1);
    expect(first.state).toBe("up");

    await tsAdapter.stop();
    now = 500;
    const afterStop = await tsAdapter.status(8787, config);
    expect(detectCalls).toBe(2);
    expect(afterStop.state).toBe("up");

    // 空白 tailscaleUrl 应返回 undefined 而非空串 ""
    const emptyTs = new TailscaleTunnelAdapter({
      detect: async () => ({ installed: true, loggedIn: true, funnelActive: false }),
      enable: async () => ({
        installed: true,
        loggedIn: true,
        funnelActive: true,
        url: "https://persisted.tailnet.ts.net",
      }),
      disable: async () => undefined,
    });
    expect(emptyTs.currentUrl(makeConfig({ tailscaleUrl: "   " }))).toBeUndefined();

    // start() 在 funnelActive=true 时回填 config.tailscaleUrl、触发 saveConfig 并同步动态域名，随后 stop() 停止渠道并清空动态域名
    const tsConfig = makeConfig({ tunnelMode: "tailscale" });
    let saved = 0;
    const syncedUrls: string[][] = [];
    const coordinator = new TunnelCoordinator({
      config: tsConfig,
      getLocalPort: () => 8787,
      onPublicUrlsChange: (urls) => {
        syncedUrls.push(urls);
      },
      saveConfig: () => {
        saved += 1;
      },
      adapters: {
        named: new StubAdapter("named"),
        quick: new StubAdapter("quick"),
        tailscale: emptyTs,
      },
    });
    await coordinator.start();
    expect(tsConfig.tailscaleUrl).toBe("https://persisted.tailnet.ts.net");
    expect(saved).toBe(1);
    expect(syncedUrls.at(-1)).toEqual(["https://persisted.tailnet.ts.net"]);

    await coordinator.stop();
    expect(syncedUrls.at(-1)).toEqual([]);
  });

  it("并发 switchMode 必须串行化执行，不破坏单通道互斥不变量", async () => {
    const config = makeConfig({ tunnelMode: "none" });
    let releaseQuickStart!: () => void;
    const quickStartGate = new Promise<void>((resolve) => {
      releaseQuickStart = resolve;
    });
    const events: string[] = [];

    const quick = new StubAdapter("quick");
    const origQuickStart = quick.start.bind(quick);
    quick.start = async () => {
      events.push("quick:start:enter");
      await quickStartGate;
      const res = await origQuickStart();
      events.push("quick:start:exit");
      return res;
    };
    const origQuickStop = quick.stop.bind(quick);
    quick.stop = async () => {
      events.push("quick:stop");
      await origQuickStop();
    };

    const tailscale = new StubAdapter("tailscale");
    const origTsStart = tailscale.start.bind(tailscale);
    tailscale.start = async () => {
      events.push("tailscale:start");
      return origTsStart();
    };

    const coordinator = new TunnelCoordinator({
      config,
      getLocalPort: () => 8787,
      onPublicUrlsChange: () => undefined,
      saveConfig: () => undefined,
      adapters: {
        named: new StubAdapter("named"),
        quick,
        tailscale,
      },
    });

    const p1 = coordinator.switchMode("quick");
    const p2 = coordinator.switchMode("tailscale");
    await Promise.resolve();
    releaseQuickStart();
    await Promise.all([p1, p2]);

    // 必须等 quick:start 完成后，第二次切换才会先停 quick 再启 tailscale
    expect(events).toEqual(["quick:start:enter", "quick:start:exit", "quick:stop", "tailscale:start"]);
    expect(quick.running).toBe(false);
    expect(tailscale.running).toBe(true);
    expect(config.tunnelMode).toBe("tailscale");
  });

  it("TailscaleTunnelAdapter 并发 detect 合并请求，且旧 detect 返回时不覆盖 start/stop 最新快照", async () => {
    let resolveDetect!: (info: TailscaleInfo) => void;
    let detectCalls = 0;
    const tsAdapter = new TailscaleTunnelAdapter({
      now: () => 10_000,
      detect: () => {
        detectCalls += 1;
        return new Promise<TailscaleInfo>((resolve) => {
          resolveDetect = resolve;
        });
      },
      enable: async () => ({
        installed: true,
        loggedIn: true,
        funnelActive: false,
        approvalUrl: "https://login.tailscale.com/f/funnel?node=fresh",
      }),
    });

    const d1 = tsAdapter.detect(8787);
    const d2 = tsAdapter.detect(8787);
    expect(detectCalls).toBe(1);

    // detect 飞行中调用 start() 写入 approvalUrl
    await tsAdapter.start(8787);

    // 旧 detect 延迟返回（无 approvalUrl），不应覆盖 start() 刚写入的快照
    resolveDetect({ installed: true, loggedIn: true, funnelActive: false });
    await Promise.all([d1, d2]);

    const status = await tsAdapter.status(8787, makeConfig({ tunnelMode: "tailscale" }));
    expect(status.state).toBe("connecting");
    expect(status.tailscale?.approvalUrl).toBe("https://login.tailscale.com/f/funnel?node=fresh");
  });

  it("NamedTunnelAdapter 仅传 deps.createManager 不传 initialManager 时在构造阶段也走注入工厂", async () => {
    const created: TunnelManagerOptions[] = [];
    const config = makeConfig({
      tunnelMode: "named",
      tunnel: { cloudflaredPath: "/fake/cloudflared", configPath: "/fake/init.yml" },
    });
    const adapter = new NamedTunnelAdapter(config, undefined, {
      createManager: (opts) => {
        created.push(opts);
        return {
          status: async () => ({
            running: false,
            managed: false,
            autoRestarting: false,
            cloudflaredPath: opts.cloudflaredPath,
            configPath: opts.configPath,
            exeMissing: false,
            configMissing: false,
          }),
          cancelPendingRestart: () => undefined,
          stop: async () => undefined,
        } as unknown as TunnelManager;
      },
      probeMetrics: async () => ({ ok: false }),
    });

    expect(adapter.isConfigured()).toBe(true);
    expect(created).toHaveLength(1);
    expect(created[0]?.configPath).toBe("/fake/init.yml");
  });

  it("QuickTunnelAdapter 状态灯 4 分支、dynamicUrls 与 shutdown(false) 仍停临时隧道", async () => {
    let stopCount = 0;
    let info: QuickTunnelInfo = {
      running: false,
      downloading: true,
      url: undefined,
    };
    const fakeQuick = {
      status: () => info,
      currentUrl: () => info.url,
      isRunning: () => info.running,
      start: async () => info,
      stop: async () => {
        stopCount += 1;
        info = { ...info, running: false, url: undefined };
      },
    } as unknown as QuickTunnelManager;

    const adapter = new QuickTunnelAdapter(fakeQuick);
    expect((await adapter.status()).label).toBe("下载中");

    info = { running: true, downloading: false, url: undefined };
    expect((await adapter.status()).label).toBe("连接中");
    expect(adapter.dynamicUrls()).toEqual([]);

    info = { running: true, downloading: false, url: "https://demo.trycloudflare.com" };
    const up = await adapter.status();
    expect(up.state).toBe("up");
    expect(up.url).toBe("https://demo.trycloudflare.com");
    expect(adapter.dynamicUrls()).toEqual(["https://demo.trycloudflare.com"]);

    await adapter.shutdown();
    expect(stopCount).toBe(1);
    const down = await adapter.status();
    expect(down.state).toBe("down");
  });

  it("NamedTunnelAdapter.status() 覆盖全部状态灯分支与 mode=none 聚合", async () => {
    const baseCfg = makeConfig({
      tunnelMode: "named",
      tunnelUrl: "https://named.example.com",
      tunnel: { cloudflaredPath: "/fake/cloudflared", configPath: "/fake/a.yml" },
    });

    // 1) 未配置 manager -> unconfigured
    const unconfigured = new NamedTunnelAdapter(makeConfig({ tunnelMode: "named" }));
    expect((await unconfigured.status(8787, baseCfg)).state).toBe("unconfigured");

    // 2) exeMissing / configMissing -> unavailable
    let proc = {
      running: false,
      managed: true,
      autoRestarting: false,
      cloudflaredPath: "/fake/cloudflared",
      configPath: "/fake/a.yml",
      exeMissing: true,
      configMissing: false,
    };
    let metrics: { ok: boolean; readyConnections?: number } = { ok: false };
    const fakeManager = {
      status: async () => proc,
      cancelPendingRestart: () => undefined,
      stop: async () => undefined,
    } as unknown as TunnelManager;
    const adapter = new NamedTunnelAdapter(baseCfg, fakeManager, {
      probeMetrics: async () => metrics,
    });

    expect((await adapter.status(8787, baseCfg)).state).toBe("unavailable");

    proc = { ...proc, exeMissing: false, configMissing: true };
    expect((await adapter.status(8787, baseCfg)).state).toBe("unavailable");

    // 3) metrics.ok 且 readyConnections > 0 -> up
    proc = { ...proc, configMissing: false, running: true };
    metrics = { ok: true, readyConnections: 4 };
    expect((await adapter.status(8787, baseCfg)).state).toBe("up");

    // 4) metrics.ok 且 readyConnections === 0 -> connecting
    metrics = { ok: true, readyConnections: 0 };
    expect((await adapter.status(8787, baseCfg)).state).toBe("connecting");

    // 5) proc.running && !metrics.ok -> connecting
    metrics = { ok: false };
    expect((await adapter.status(8787, baseCfg)).state).toBe("connecting");

    // 6) !proc.running && !metrics.ok -> down
    proc = { ...proc, running: false };
    expect((await adapter.status(8787, baseCfg)).state).toBe("down");

    // 7) mode === "none" 状态灯聚合（无/有 tunnelUrl）
    const noneCoord = new TunnelCoordinator({
      config: makeConfig({ tunnelMode: "none" }),
      getLocalPort: () => 8787,
      onPublicUrlsChange: () => undefined,
      adapters: {
        named: new StubAdapter("named"),
        quick: new StubAdapter("quick"),
        tailscale: new StubAdapter("tailscale"),
      },
    });
    const noneEmpty = await noneCoord.status();
    expect(noneEmpty.state).toBe("unconfigured");
    expect(noneEmpty.label).toBe("未开启");

    await noneCoord.reloadConfig(makeConfig({ tunnelMode: "none", tunnelUrl: "https://legacy.example.com" }));
    const noneLegacy = await noneCoord.status();
    expect(noneLegacy.state).toBe("unconfigured");
    expect(noneLegacy.label).toBe("未启用管理");
    expect(noneLegacy.url).toBe("https://legacy.example.com");
  });

  it("autoStartIfConfigured 纳入串行队列，不与并发 switchMode 交错破坏单通道互斥", async () => {
    const config = makeConfig({
      tunnelMode: "named",
      tunnel: { cloudflaredPath: "/fake/cloudflared", configPath: "/fake/a.yml", autoStart: true },
    });
    let releaseNamedStart!: () => void;
    const namedStartGate = new Promise<void>((resolve) => {
      releaseNamedStart = resolve;
    });
    const events: string[] = [];

    const named = new StubAdapter("named");
    const origNamedStart = named.start.bind(named);
    named.start = async () => {
      events.push("named:autostart:enter");
      await namedStartGate;
      const res = await origNamedStart();
      events.push("named:autostart:exit");
      return res;
    };
    const origNamedStop = named.stop.bind(named);
    named.stop = async () => {
      events.push("named:stop");
      await origNamedStop();
    };

    const quick = new StubAdapter("quick");
    const origQuickStart = quick.start.bind(quick);
    quick.start = async () => {
      events.push("quick:start");
      return origQuickStart();
    };

    const coordinator = new TunnelCoordinator({
      config,
      getLocalPort: () => 8787,
      onPublicUrlsChange: () => undefined,
      saveConfig: () => undefined,
      adapters: { named, quick, tailscale: new StubAdapter("tailscale") },
    });

    const pAuto = coordinator.autoStartIfConfigured();
    const pSwitch = coordinator.switchMode("quick");
    await Promise.resolve();
    releaseNamedStart();
    await Promise.all([pAuto, pSwitch]);

    expect(events).toEqual([
      "named:autostart:enter",
      "named:autostart:exit",
      "named:stop",
      "quick:start",
    ]);
    expect(named.running).toBe(false);
    expect(quick.running).toBe(true);
  });
});
