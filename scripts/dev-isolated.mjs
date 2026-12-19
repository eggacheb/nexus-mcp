#!/usr/bin/env node
/**
 * 开发期隔离试跑模板脚本
 *
 * 在独立运行目录（默认 `.scratch/isolated-run/`）与独立端口（默认 MCP 18787 / 面板 18788）
 * 拉起 v2 桌面端托盘宿主或独立无头服务端（`--server-only`），彻底隔离宿主机在线实例，
 * 绝不读取或写入仓库根目录 `config.json`。
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const DEFAULT_REPO_ROOT = path.resolve(__dirname, '..');

function normalizeForCompare(targetPath) {
  const resolved = path.resolve(targetPath);
  return process.platform === 'win32' ? resolved.toLowerCase() : resolved;
}

function parsePort(raw, fallback, label) {
  if (raw === undefined || raw === null || raw === '') return fallback;
  const n = Number(raw);
  if (!Number.isInteger(n) || n < 1 || n > 65535) {
    throw new Error(`无效的 ${label} 端口: ${raw}`);
  }
  return n;
}

function parseArgs(argv) {
  const opts = {
    serverOnly: false,
    dryRun: false,
    help: false,
    workdir: undefined,
    port: undefined,
    panelPort: undefined,
    serverBin: undefined,
    desktopBin: undefined,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--server-only') {
      opts.serverOnly = true;
    } else if (arg === '--dry-run') {
      opts.dryRun = true;
    } else if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (arg === '--workdir' && i + 1 < argv.length) {
      opts.workdir = argv[++i];
    } else if (arg === '--port' && i + 1 < argv.length) {
      opts.port = argv[++i];
    } else if (arg === '--panel-port' && i + 1 < argv.length) {
      opts.panelPort = argv[++i];
    } else if (arg === '--server-bin' && i + 1 < argv.length) {
      opts.serverBin = argv[++i];
    } else if (arg === '--desktop-bin' && i + 1 < argv.length) {
      opts.desktopBin = argv[++i];
    } else {
      throw new Error(`未知参数: ${arg}`);
    }
  }
  return opts;
}

function exeName(base) {
  return process.platform === 'win32' ? `${base}.exe` : base;
}

function firstExisting(candidates) {
  for (const p of candidates) {
    if (p && fs.existsSync(p)) return p;
  }
  return candidates[0] ?? '';
}

export function resolveBinaryPaths(repoRoot, opts = {}) {
  const serverName = exeName('nexus-server');
  const desktopName = exeName('nexus-mcp');

  const serverBin = opts.serverBin
    ? path.resolve(opts.serverBin)
    : firstExisting([
        path.join(repoRoot, 'crates', 'target', 'release', serverName),
        path.join(repoRoot, 'crates', 'target', 'debug', serverName),
        path.join(repoRoot, 'build', 'package', serverName),
      ]);

  const desktopBin = opts.desktopBin
    ? path.resolve(opts.desktopBin)
    : firstExisting([
        path.join(repoRoot, 'src-tauri', 'target', 'release', desktopName),
        path.join(repoRoot, 'src-tauri', 'target', 'debug', desktopName),
        path.join(repoRoot, 'build', 'package', desktopName),
      ]);

  return { serverBin, desktopBin };
}

export function buildIsolatedSpec({
  repoRoot = DEFAULT_REPO_ROOT,
  env = process.env,
  argv = [],
} = {}) {
  const opts = parseArgs(argv);
  const workdir = opts.workdir
    ? path.resolve(opts.workdir)
    : env.NEXUS_ISOLATED_WORKDIR
      ? path.resolve(env.NEXUS_ISOLATED_WORKDIR)
      : path.join(repoRoot, '.scratch', 'isolated-run');

  const rawMcpPort = opts.port ?? env.NEXUS_ISOLATED_PORT;
  const rawPanelPort = opts.panelPort ?? env.NEXUS_ISOLATED_PANEL_PORT;
  const portExplicit = rawMcpPort !== undefined && rawMcpPort !== null && rawMcpPort !== '';
  const panelPortExplicit =
    rawPanelPort !== undefined && rawPanelPort !== null && rawPanelPort !== '';

  const mcpPort = parsePort(rawMcpPort, 18787, 'MCP');
  const panelPort = parsePort(rawPanelPort, 18788, '本地面板');

  if (mcpPort === panelPort) {
    throw new Error(`MCP 端口与本地面板端口不能相同: ${mcpPort}`);
  }

  const configPath = path.join(workdir, 'config.json');
  const sandboxDir = path.join(workdir, 'sandbox');
  const logDir = path.join(workdir, 'logs');

  // 严禁指向仓库根 config.json（Windows 忽略路径大小写比较）
  if (normalizeForCompare(configPath) === normalizeForCompare(path.join(repoRoot, 'config.json'))) {
    throw new Error('隔离配置路径不能指向仓库根 config.json');
  }

  const mutexName =
    env.NEXUS_TRAY_MUTEX || `Global\\nexus-mcp-isolated-${mcpPort}-${panelPort}`;

  const { serverBin, desktopBin } = resolveBinaryPaths(repoRoot, opts);

  const childEnv = {
    ...env,
    NEXUS_MCP_CONFIG: configPath,
    NEXUS_MCP_LOG_DIR: logDir,
    NEXUS_TRAY_WORKDIR: workdir,
    NEXUS_TRAY_MUTEX: mutexName,
    NEXUS_TRAY_MCP_PORT: String(mcpPort),
    NEXUS_TRAY_PANEL_PORT: String(panelPort),
    NEXUS_TUNNEL_EXTERNAL: 'off',
    NEXUS_TRAY_SERVER_BIN: serverBin,
  };

  return {
    repoRoot,
    workdir,
    configPath,
    sandboxDir,
    logDir,
    mcpPort,
    panelPort,
    portExplicit,
    panelPortExplicit,
    serverOnly: opts.serverOnly,
    dryRun: opts.dryRun,
    help: opts.help,
    serverBin,
    desktopBin,
    childEnv,
  };
}

function writeJsonAtomic(filePath, obj) {
  const tmpPath = `${filePath}.${process.pid}.${crypto.randomBytes(4).toString('hex')}.tmp`;
  fs.writeFileSync(tmpPath, `${JSON.stringify(obj, null, 2)}\n`, 'utf8');
  fs.renameSync(tmpPath, filePath);
}

export function ensureIsolatedConfig(spec) {
  fs.mkdirSync(spec.workdir, { recursive: true });
  fs.mkdirSync(spec.sandboxDir, { recursive: true });
  fs.mkdirSync(spec.logDir, { recursive: true });

  if (!fs.existsSync(spec.configPath)) {
    const generatedToken = crypto.randomBytes(24).toString('hex');
    const initialConfig = {
      root: spec.sandboxDir,
      port: spec.mcpPort,
      panelPort: spec.panelPort,
      token: generatedToken,
      logLevel: 'info',
    };
    writeJsonAtomic(spec.configPath, initialConfig);
    return;
  }

  const existing = JSON.parse(fs.readFileSync(spec.configPath, 'utf8'));
  if (!existing || typeof existing !== 'object' || Array.isArray(existing)) {
    throw new Error(`隔离配置文件格式非法（需为 JSON 对象）: ${spec.configPath}`);
  }

  let dirty = false;
  if (spec.portExplicit && existing.port !== spec.mcpPort) {
    existing.port = spec.mcpPort;
    dirty = true;
  }
  if (spec.panelPortExplicit && existing.panelPort !== spec.panelPort) {
    existing.panelPort = spec.panelPort;
    dirty = true;
  }
  if (dirty) {
    writeJsonAtomic(spec.configPath, existing);
  }
}

export function killProcessTree(pid) {
  return new Promise((resolve) => {
    if (!pid) return resolve();
    if (process.platform === 'win32') {
      const killer = spawn('taskkill', ['/PID', String(pid), '/T', '/F'], {
        stdio: 'ignore',
        windowsHide: true,
      });
      killer.on('error', () => resolve());
      killer.on('exit', () => resolve());
    } else {
      try {
        process.kill(-pid, 'SIGTERM');
      } catch {
        try {
          process.kill(pid, 'SIGTERM');
        } catch {
          // ignore
        }
      }
      resolve();
    }
  });
}

function printUsage() {
  console.log(`用法: node scripts/dev-isolated.mjs [选项]

选项:
  --server-only          仅拉起独立无头服务端（nexus-server），不启动桌面端窗口
  --dry-run              仅初始化隔离目录并打印运行参数，不启动子进程
  --workdir <dir>        自定义隔离运行目录（默认 .scratch/isolated-run）
  --port <port>          MCP 服务端口（默认 18787，可用 NEXUS_ISOLATED_PORT 覆盖）
  --panel-port <port>    本地面板端口（默认 18788，可用 NEXUS_ISOLATED_PANEL_PORT 覆盖）
  --server-bin <path>    指定 nexus-server 可执行文件路径
  --desktop-bin <path>   指定 nexus-mcp 桌面端可执行文件路径
  -h, --help             显示帮助`);
}

async function main() {
  const spec = buildIsolatedSpec({
    repoRoot: DEFAULT_REPO_ROOT,
    env: process.env,
    argv: process.argv.slice(2),
  });

  if (spec.help) {
    printUsage();
    return;
  }

  ensureIsolatedConfig(spec);

  const targetBin = spec.serverOnly ? spec.serverBin : spec.desktopBin;
  const targetArgs = spec.serverOnly ? ['--config', spec.configPath] : [];

  if (spec.dryRun) {
    console.log(
      JSON.stringify(
        {
          mode: spec.serverOnly ? 'server-only' : 'desktop',
          targetBin,
          targetArgs,
          workdir: spec.workdir,
          configPath: spec.configPath,
          sandboxDir: spec.sandboxDir,
          mcpPort: spec.mcpPort,
          panelPort: spec.panelPort,
          mutex: spec.childEnv.NEXUS_TRAY_MUTEX,
          serverBin: spec.childEnv.NEXUS_TRAY_SERVER_BIN,
        },
        null,
        2
      )
    );
    return;
  }

  if (!fs.existsSync(targetBin)) {
    throw new Error(
      `未找到可执行文件: ${targetBin}。请先运行 npm run build:server 或 npm run build:desktop。`
    );
  }

  console.error(
    `[dev-isolated] 启动${spec.serverOnly ? '独立无头服务端' : '桌面端托盘宿主'}: ` +
      `MCP=127.0.0.1:${spec.mcpPort}, 面板=127.0.0.1:${spec.panelPort}, 运行目录=${spec.workdir}`
  );

  const child = spawn(targetBin, targetArgs, {
    cwd: spec.workdir,
    env: spec.childEnv,
    stdio: 'inherit',
    detached: process.platform !== 'win32',
  });

  let cleaning = false;
  const cleanup = () => {
    if (cleaning) return;
    cleaning = true;
    void killProcessTree(child.pid);
  };
  process.on('SIGINT', cleanup);
  process.on('SIGTERM', cleanup);

  const detachSignals = () => {
    process.off('SIGINT', cleanup);
    process.off('SIGTERM', cleanup);
  };

  await new Promise((resolve, reject) => {
    child.on('error', (err) => {
      detachSignals();
      reject(err);
    });
    child.on('exit', (code, signal) => {
      detachSignals();
      if (signal) {
        process.exitCode = 0;
      } else {
        process.exitCode = code ?? 0;
      }
      resolve();
    });
  });
}

const isEntry =
  process.argv[1] && path.resolve(process.argv[1]) === path.resolve(__filename);
if (isEntry) {
  main().catch((err) => {
    console.error(`[dev-isolated] 失败: ${err.message}`);
    process.exitCode = 1;
  });
}
