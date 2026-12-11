import { spawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const projectRoot = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
  "..",
);

export interface RunningServer {
  port: number;
  panelPort: number;
  mcpUrl: URL;
  panelUrl: string;
  configPath: string;
  stderrText(): string;
  stop(): Promise<void>;
}

export interface StartOptions {
  root?: string;
  token?: string;
  logLevel?: string;
  ingressMode?: "google" | "any";
  commandPolicy?: Record<string, unknown>;
  tunnelUrl?: string;
  tailscaleUrl?: string;
  /** config.json 的 tunnel 段，透传给服务的隧道管理器 */
  tunnel?: Record<string, unknown>;
  /** config.json 的 upstreams 段 */
  upstreams?: Record<string, unknown>;
  /** config.json 的 upstreamMedia 段 */
  upstreamMedia?: Record<string, unknown>;
  /** NEXUS_TUNNEL_STUB：插在 cloudflared 参数最前面的 stub 脚本路径 */
  tunnelStubPath?: string;
  /** 附加环境变量（如 NEXUS_MCP_EXECUTOR / NEXUS_MCP_LOG_DIR） */
  env?: Record<string, string>;
}

/** WHATWG Fetch 标准禁止访问的 bad ports（如 6000、6665-6669、6697、10080 等），Windows 临时端口偶发命中会导致 undici 抛 Error: bad port */
const FETCH_BAD_PORTS = new Set([
  1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104,
  109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515,
  526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993, 995, 1719, 1720, 1723, 2049,
  3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668, 6669, 6697, 10080,
]);

export function freePort(exclude?: ReadonlySet<number>): Promise<number> {
  const openProbe = (): Promise<{ server: net.Server; port: number }> =>
    new Promise((resolve, reject) => {
      const probe = net.createServer();
      probe.once("error", reject);
      probe.listen(0, "127.0.0.1", () => {
        const address = probe.address();
        const port = typeof address === "object" && address ? address.port : 0;
        resolve({ server: probe, port });
      });
    });

  const closeAll = async (servers: net.Server[]) => {
    await Promise.all(
      servers.map(
        (srv) =>
          new Promise<void>((resolve) => {
            srv.close(() => resolve());
          }),
      ),
    );
  };

  return (async () => {
    // 探测过程中暂不释放未命中的 socket，防止 Windows 短期端口分配器立刻回收并再次返回同一端口
    const held: net.Server[] = [];
    try {
      for (let attempt = 0; attempt < 20; attempt += 1) {
        const { server, port } = await openProbe();
        held.push(server);
        if (port > 0 && !FETCH_BAD_PORTS.has(port) && !exclude?.has(port)) {
          return port;
        }
      }
      throw new Error("无法分配避开 Fetch bad ports 与排除集的本机临时端口");
    } finally {
      await closeAll(held);
    }
  })();
}

function waitForPort(port: number, timeoutMs = 15_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    const attempt = () => {
      const socket = net.connect({ port, host: "127.0.0.1" });
      socket.once("connect", () => {
        socket.destroy();
        resolve();
      });
      socket.once("error", () => {
        socket.destroy();
        if (Date.now() > deadline) {
          reject(new Error(`服务在 ${timeoutMs}ms 内没有监听 ${port}`));
          return;
        }
        setTimeout(attempt, 50);
      });
    };
    attempt();
  });
}

/** 终止测试子进程并等待退出（超时兜底 SIGKILL），避免 Unix 异步落盘导致 rmSync 撞 ENOTEMPTY */
export async function stopChildProcess(child: ChildProcess, timeoutMs = 3000): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return;
  child.kill();
  await new Promise<void>((resolve) => {
    if (child.exitCode !== null || child.signalCode !== null) {
      resolve();
      return;
    }
    const timer = setTimeout(() => {
      try {
        child.kill("SIGKILL");
      } catch {
        // ignore
      }
      resolve();
    }, timeoutMs);
    child.once("exit", () => {
      clearTimeout(timer);
      resolve();
    });
  });
}

/** 起一个真实的 dist 进程；面板与 MCP 各占一个空闲端口 */
export async function startServer(options: StartOptions = {}): Promise<RunningServer> {
  const port = await freePort();
  const panelPort = await freePort(new Set([port]));
  const configDir = mkdtempSync(path.join(os.tmpdir(), "nexus-mcp-test-"));
  const configPath = path.join(configDir, "config.json");
  writeFileSync(
    configPath,
    JSON.stringify(
      {
        root: options.root ?? projectRoot,
        transport: "http",
        port,
        panelPort,
        token: options.token ?? "",
        shell: "auto",
        ...(options.logLevel ? { logLevel: options.logLevel } : {}),
        ...(options.ingressMode ? { ingressMode: options.ingressMode } : {}),
        ...(options.commandPolicy ? { commandPolicy: options.commandPolicy } : {}),
        ...(options.tunnelUrl ? { tunnelUrl: options.tunnelUrl } : {}),
        ...(options.tailscaleUrl ? { tailscaleUrl: options.tailscaleUrl } : {}),
        // 默认把 metrics 端口钉到 1：跑测试的机器上可能有真 cloudflared 占着 20241，
        // 不隔离的话隧道用例会被机器状态带偏。用例要测就自己传 metricsPort 覆盖。
        ...(options.tunnel ? { tunnel: { metricsPort: 1, ...options.tunnel } } : {}),
        ...(options.upstreams ? { upstreams: options.upstreams } : {}),
        ...(options.upstreamMedia ? { upstreamMedia: options.upstreamMedia } : {}),
      },
      null,
      2,
    ),
    "utf8",
  );

  const child: ChildProcess = spawn(process.execPath, [path.join(projectRoot, "dist", "index.js")], {
    cwd: projectRoot,
    env: {
      ...process.env,
      NEXUS_MCP_CONFIG: configPath,
      // 测试机上可能跑着真隧道，外部进程检测一律关闭，用例只管自己拉起的进程
      NEXUS_TUNNEL_EXTERNAL: "off",
      // 测试默认关闭后台公网 CIDR 刷新，用例需要桩服务时通过 options.env 覆写
      NEXUS_GOOGLE_CIDR_URL: "off",
      ...(options.tunnelStubPath ? { NEXUS_TUNNEL_STUB: options.tunnelStubPath } : {}),
      ...(options.env ?? {}),
    },
    stdio: ["ignore", "pipe", "pipe"],
  });

  let stderr = "";
  child.stderr?.setEncoding("utf8");
  child.stderr?.on("data", (chunk: string) => {
    stderr += chunk;
  });

  const stopChildAndClean = async (): Promise<void> => {
    await stopChildProcess(child);
    rmSync(configDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  };

  try {
    await waitForPort(port);
    await waitForPort(panelPort);
  } catch (error) {
    await stopChildAndClean();
    throw new Error(`${(error as Error).message}\n服务输出:\n${stderr}`);
  }

  return {
    port,
    panelPort,
    mcpUrl: new URL(`http://127.0.0.1:${port}/mcp`),
    panelUrl: `http://127.0.0.1:${panelPort}`,
    configPath,
    stderrText: () => stderr,
    async stop() {
      await stopChildAndClean();
    },
  };
}
