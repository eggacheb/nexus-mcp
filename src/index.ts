import { spawn } from "node:child_process";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { loadConfig, resolveUpstreamMedia } from "./config.js";
import { closeExecutor } from "./executor.js";
import { collectConfigSecrets, configureLogger, logError, logInfo, logWarn, resolveLogDir } from "./log.js";
import { createMcpService } from "./mcpService.js";
import { startPanel } from "./panel.js";
import { applyMacOsSystemProxy, mergeNoProxyEnv } from "./proxy.js";
import { createServer } from "./server.js";
import { TunnelCoordinator } from "./tunnelCoordinator.js";
import { UpstreamManager } from "./upstreamManager.js";
import { transformUpstreamToolResult } from "./upstreamMedia.js";
import { VERSION } from "./version.js";

// 本机网络经 HTTP 代理出网（HTTPS_PROXY/ALL_PROXY），Node 24 的 fetch 默认不理会这些
// 环境变量——面板的公网可达性探测会直连 Cloudflare 而超时。打开 NODE_USE_ENV_PROXY 让
// fetch 跟随系统代理与 NO_PROXY（无代理环境的机器上这个开关是空操作）。
process.env.NODE_USE_ENV_PROXY = process.env.NODE_USE_ENV_PROXY ?? "1";
applyMacOsSystemProxy();
// 跨平台无条件合并回环豁免进 NO_PROXY / no_proxy，避免本机回环流量误走系统代理
mergeNoProxyEnv(process.env);

/** 打包版双击启动时替用户把面板拉起来（Windows 走 cmd start，macOS 走 /usr/bin/open） */
function openPanelInBrowser(url: string): void {
  try {
    if (process.platform === "win32") {
      spawn("cmd", ["/c", "start", "", url], { detached: true, stdio: "ignore", windowsHide: true }).unref();
    } else if (process.platform === "darwin") {
      spawn("/usr/bin/open", [url], { detached: true, stdio: "ignore" }).unref();
    }
  } catch (error) {
    logWarn("panel.open_browser_failed", { url, err: (error as Error).message });
  }
}

/**
 * 顶层 await 会挡住把整包打成 CJS 单文件（SEA 只吃 CJS），所以入口收进一个函数。
 */
async function main(): Promise<void> {
  const config = loadConfig();
  configureLogger({
    level: config.logLevel,
    logDir: resolveLogDir(),
    getSecret: () => config.token,
    getSecrets: () => collectConfigSecrets(config),
  });

  // --stdio 优先于配置，方便本机客户端与测试固定走 stdio
  const useStdio = process.argv.includes("--stdio") || config.transport === "stdio";

  if (useStdio) {
    let server!: ReturnType<typeof createServer>;
    const upstreamManager = new UpstreamManager(config, {
      onToolsChanged: () => {
        try {
          void Promise.resolve(server?.sendToolListChanged()).catch(() => undefined);
        } catch {
          // ignore
        }
      },
    });
    server = createServer(config, {
      upstreamManager,
      transformUpstreamResult: (result) =>
        transformUpstreamToolResult(result, {
          hasActivePublicTunnel: () => false,
          getMaxImageBytes: () => resolveUpstreamMedia(config.upstreamMedia).maxImageMb * 1024 * 1024,
          getMaxTextBytes: () => resolveUpstreamMedia(config.upstreamMedia).maxTextKb * 1024,
          issueBufferMediaLink: () => null,
        }),
    });
    const transport = new StdioServerTransport();
    let stdioStopping = false;
    const shutdownStdio = async (): Promise<void> => {
      if (stdioStopping) return;
      stdioStopping = true;
      let timer: NodeJS.Timeout | undefined;
      try {
        await Promise.race([
          Promise.allSettled([upstreamManager.stop(), closeExecutor()]),
          new Promise<void>((resolve) => {
            timer = setTimeout(resolve, 2_000);
            timer.unref();
          }),
        ]);
      } finally {
        if (timer) clearTimeout(timer);
      }
      process.exit(0);
    };
    transport.onclose = () => {
      void shutdownStdio();
    };
    process.stdin.once("end", () => void shutdownStdio());
    process.stdin.once("close", () => void shutdownStdio());
    process.on("SIGINT", () => void shutdownStdio());
    process.on("SIGTERM", () => void shutdownStdio());
    await server.connect(transport);
    // stdio 模式下 stdout 属于协议通道，日志一律走 stderr 与磁盘文件
    logInfo("service.ready", { transport: "stdio", version: VERSION, root: config.root });
    return;
  }

  const service = createMcpService(config);
  await service.start();

  const tunnelCoordinator = new TunnelCoordinator({
    config,
    getLocalPort: () => service.port(),
    onPublicUrlsChange: (urls) => service.setDynamicPublicUrls(urls),
  });
  service.setActivePublicUrlProvider(() => tunnelCoordinator.activeMediaUrl());
  if (config.tunnel) logInfo("tunnel.enabled");

  let stopping = false;
  let panel!: Awaited<ReturnType<typeof startPanel>>;
  const shutdown = async () => {
    if (stopping) return;
    stopping = true;
    await panel?.close();
    // 进程退出/热切换时 stop() 默认保留持久化会话索引，供新进程重启后透明恢复
    await service.stop();
    process.exit(0);
  };

  panel = await startPanel(config, service, tunnelCoordinator, () => shutdown());
  await tunnelCoordinator.autoStartIfConfigured();

  logInfo("service.ready", { version: VERSION, panel: panel.url });
  if (process.argv.includes("--open-panel")) openPanelInBrowser(panel.url);
  process.on("SIGINT", () => void shutdown());
  process.on("SIGTERM", () => void shutdown());
}

main().catch((error: unknown) => {
  logError("service.boot_failed", { err: (error as Error).message });
  process.exit(1);
});
