/**
 * 打包产物冒烟：拿 build/package 当「用户安装后的目录」，在最小环境下跑一遍。
 *
 * 覆盖的验收线：
 * - Windows：PATH 只留 System32、NEXUS_GIT_BASH 指向不存在的文件；首次运行在 exe 同目录生成 config.json 与 workspace
 * - macOS：注入隔离 HOME / TMPDIR / PATH=/usr/bin:/bin，拉起 Nexus MCP.app/Contents/MacOS/{nexus-server,nexus-mcp}，
 *   验证首次运行在 $HOME/Library/Application Support/nexus-mcp/ 生成 config.json 与 workspace 且绝不污染 .app 包内部
 * - 通过 MCP 客户端入口连上并调一次 read
 * - 面板起得来，地址与端口和配置一致，版本号可见，退出全停
 *
 * 用法：`npm run package`（或 `npm run package:stage`）之后跑 `npm run package:smoke`。
 */
import { execFileSync, spawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const isDarwin = process.platform === "darwin";
const isWin = process.platform === "win32";
const exeSuffix = isWin ? ".exe" : "";
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const stageDir = path.join(root, "build", "package");
const tempRoot = realpathSync(mkdtempSync(path.join(os.tmpdir(), "nexus-mcp-pkg-smoke-")));
const appDir = path.join(tempRoot, "app");
const isolatedHome = path.join(tempRoot, "home");
const binDir = isDarwin ? path.join(appDir, "Nexus MCP.app", "Contents", "MacOS") : appDir;
const dataDir = isDarwin
  ? path.join(isolatedHome, "Library", "Application Support", "nexus-mcp")
  : appDir;
const sysRoot = process.env.SystemRoot ?? "C:\\Windows";
const version = (JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")) as { version: string })
  .version;

function check(ok: boolean, message: string): void {
  if (ok) {
    console.log(`  ok  ${message}`);
    return;
  }
  console.error(`  NG  ${message}`);
  throw new Error(`断言失败：${message}`);
}

/**
 * Windows 上刚被 kill 的进程还会短暂占着 exe，删目录要重试。
 * 重试仍失败只警告：临时目录残留是环境噪音，不该把冒烟结论带成失败。
 */
function cleanup(): void {
  try {
    rmSync(tempRoot, { recursive: true, force: true, maxRetries: 30, retryDelay: 200 });
  } catch (error) {
    console.error(`  (临时目录没删干净，可手动删 ${tempRoot}：${(error as Error).message})`);
  }
}

function samePath(a: string, b: string): boolean {
  const ra = path.resolve(a);
  const rb = path.resolve(b);
  return isWin ? ra.toLowerCase() === rb.toLowerCase() : ra === rb;
}

/** 等子进程响应 quit\n 自然退出（优先优雅退出，超时再升级 SIGTERM -> SIGKILL） */
async function stopChild(child: ChildProcess): Promise<void> {
  const isExited = (): boolean => child.exitCode !== null || child.signalCode !== null;
  if (isExited()) return;
  const waitExit = (ms: number): Promise<boolean> =>
    new Promise<boolean>((resolve) => {
      if (isExited()) {
        resolve(true);
        return;
      }
      const timer = setTimeout(() => {
        child.off("exit", onExit);
        resolve(false);
      }, ms);
      const onExit = (): void => {
        clearTimeout(timer);
        resolve(true);
      };
      child.once("exit", onExit);
    });

  if (await waitExit(5000)) return;
  try {
    child.kill("SIGTERM");
  } catch {
    // ignore
  }
  if (await waitExit(2000)) return;
  try {
    child.kill("SIGKILL");
  } catch {
    // ignore
  }
  await waitExit(1000);
}

/** 模拟一台精简环境的机器：Windows 只留 System32，macOS 只留 /usr/bin:/bin + 隔离 HOME/TMPDIR */
function minimalEnv(): Record<string, string> {
  if (isWin) {
    return {
      PATH: `${path.join(sysRoot, "System32")};${sysRoot}`,
      SystemRoot: sysRoot,
      TEMP: os.tmpdir(),
      TMP: os.tmpdir(),
      USERPROFILE: path.join(tempRoot, "user"),
      LOCALAPPDATA: path.join(tempRoot, "local"),
      APPDATA: path.join(tempRoot, "roaming"),
      NEXUS_GIT_BASH: path.join(tempRoot, "no-git", "bash.exe"),
    };
  }
  mkdirSync(isolatedHome, { recursive: true });
  return {
    HOME: isolatedHome,
    TMPDIR: os.tmpdir(),
    PATH: "/usr/bin:/bin",
  };
}

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => {
      const address = probe.address();
      const port = typeof address === "object" && address ? address.port : 0;
      probe.close(() => resolve(port));
    });
  });
}

function waitForPort(port: number, timeoutMs = 20_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    const attempt = (): void => {
      const socket = net.connect({ port, host: "127.0.0.1" });
      socket.once("connect", () => {
        socket.destroy();
        resolve();
      });
      socket.once("error", () => {
        socket.destroy();
        if (Date.now() > deadline) {
          reject(new Error(`端口 ${port} 在 ${timeoutMs}ms 内没有监听`));
          return;
        }
        setTimeout(attempt, 50);
      });
    };
    attempt();
  });
}

async function smokeStdio(): Promise<void> {
  const serverBin = `nexus-server${exeSuffix}`;
  console.log(`\n== stdio：协议层 ${serverBin} --stdio 连上并调一次 read`);
  const exe = path.join(binDir, serverBin);
  const transport = new StdioClientTransport({
    command: exe,
    args: ["--stdio"],
    cwd: binDir,
    env: minimalEnv(),
    stderr: "inherit",
  });

  const client = new Client({ name: "nexus-mcp-package-smoke", version: "0" });
  await client.connect(transport);
  try {
    const listed = await client.listTools();
    check(listed.tools.length === 10, `工具数量为 10（实际 ${listed.tools.length}）`);

    const workspace = path.join(dataDir, "workspace");
    check(existsSync(workspace), "首次运行建出了 workspace 目录");

    const configFile = path.join(dataDir, "config.json");
    check(existsSync(configFile), "首次运行生成了 config.json");
    if (isDarwin) {
      check(!existsSync(path.join(binDir, "config.json")), ".app 包内部未被 config.json 污染");
      check(!existsSync(path.join(binDir, "workspace")), ".app 包内部未被 workspace 污染");
    }

    const config = JSON.parse(readFileSync(configFile, "utf8")) as { token?: string; root?: string };
    check(/^[0-9a-f]{32}$/.test(config.token ?? ""), "config.json 里带随机令牌");
    check(
      samePath(config.root ?? "", workspace),
      "默认根目录指向数据目录的 workspace",
    );

    mkdirSync(workspace, { recursive: true });
    writeFileSync(path.join(workspace, "probe.txt"), "打包冒烟标记 PACKAGE-SMOKE-OK\n", "utf8");
    const result = await client.callTool({ name: "read", arguments: { path: "probe.txt" } });
    check(!result.isError, "read 没有返回错误");
    check(JSON.stringify(result).includes("PACKAGE-SMOKE-OK"), "read 读回了探针文件内容");
  } finally {
    await client.close().catch(() => {});
  }
}

async function smokePanel(): Promise<void> {
  console.log("\n== http：面板地址、端口与版本号");
  const port = await freePort();
  const panelPort = await freePort();
  const configFile = path.join(dataDir, "config.json");
  const config = JSON.parse(readFileSync(configFile, "utf8")) as Record<string, unknown>;
  writeFileSync(
    configFile,
    `${JSON.stringify({ ...config, transport: "http", port, panelPort }, null, 2)}\n`,
    "utf8",
  );

  const trayBin = path.join(binDir, `nexus-mcp${exeSuffix}`);
  const child = spawn(trayBin, [], {
    cwd: binDir,
    env: {
      ...minimalEnv(),
      NEXUS_TRAY_HEADLESS: "1",
      NEXUS_TRAY_MUTEX: `Local\\nexus-pkg-smoke-${process.pid}`,
      NEXUS_TRAY_NO_BROWSER: "1",
    },
    stdio: ["pipe", "pipe", "pipe"],
  });
  let stderr = "";
  child.stdout?.setEncoding("utf8");
  child.stderr?.setEncoding("utf8");
  child.stderr?.on("data", (chunk: string) => {
    stderr += chunk;
  });

  try {
    await waitForPort(port);
    await waitForPort(panelPort);

    const health = await fetch(`http://127.0.0.1:${port}/health`);
    check(health.status === 200, `MCP /health 返回 200（端口 ${port}）`);

    const status = (await (await fetch(`http://127.0.0.1:${panelPort}/api/status`)).json()) as {
      service: { port: number; url: string };
      panelPort: number;
      version: string;
      root: string;
    };
    check(status.service.port === port, `MCP 端口为 ${port}`);
    check(
      status.service.url === `http://127.0.0.1:${port}/mcp`,
      `MCP 地址为 http://127.0.0.1:${port}/mcp`,
    );
    check(status.panelPort === panelPort, `面板端口为 ${panelPort}`);
    check(status.version === version, `状态接口版本号是 ${version}`);
    check(
      samePath(status.root, path.join(dataDir, "workspace")),
      "根目录指向数据目录的 workspace",
    );

    const html = await (await fetch(`http://127.0.0.1:${panelPort}/`)).text();
    check(html.includes(`id="app-version"`) && html.includes(`v${version}`), "面板页头印着版本号");
    check(html.includes(`id="restart"`) && html.includes("color-scheme: light"), "面板是日间版并带重启按钮");
  } catch (error) {
    console.error(`服务输出：\n${stderr}`);
    throw error;
  } finally {
    try {
      child.stdin?.write("quit\n");
      child.stdin?.end();
    } catch {
      // ignore
    }
    await stopChild(child);
  }
}

async function main(): Promise<void> {
  const stageBinDir = isDarwin
    ? path.join(stageDir, "Nexus MCP.app", "Contents", "MacOS")
    : stageDir;
  for (const base of ["nexus-mcp", "nexus-server", "nexus-executor"]) {
    const name = `${base}${exeSuffix}`;
    if (!existsSync(path.join(stageBinDir, name))) {
      console.error(`缺少 ${name}，先跑 npm run package:stage 或 npm run package 产出 build/package。`);
      process.exit(1);
    }
  }
  check(!existsSync(path.join(stageDir, "启动.cmd")), "已淘汰旧的 启动.cmd");

  // 等同用户解压/安装：拷一份干净目录，不带任何开发文件（macOS 用 ditto 保留 bundle 元数据与签名）
  if (isDarwin) {
    execFileSync("ditto", [stageDir, appDir], { stdio: "inherit" });
  } else {
    cpSync(stageDir, appDir, { recursive: true });
  }

  try {
    await smokeStdio();
    await smokePanel();
    console.log(`\n打包冒烟通过，版本 ${version}`);
  } finally {
    cleanup();
  }
}

main().catch((error: unknown) => {
  console.error(`\n打包冒烟失败：${(error as Error).message}`);
  cleanup();
  process.exit(1);
});
