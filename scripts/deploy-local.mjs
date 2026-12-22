#!/usr/bin/env node
/**
 * 本地一键构建、冒烟并触发延迟热切换（不依赖 pnpm POSIX npm wrapper）。
 *
 * 用法：
 *   node scripts/deploy-local.mjs
 *   node scripts/deploy-local.mjs --target <dir> --stage-dir <dir> [--skip-build] [--skip-smoke] [--reuse-stage] [--dry-run] [--allow-unsafe-local-worker]
 */
import { execFileSync, execSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import {
  appendFileSync,
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const rootDir = path.resolve(path.dirname(__filename), "..");

export function binName(base, platform = process.platform) {
  return platform === "win32" ? `${base}.exe` : base;
}

const TRAY_EXE = binName("nexus-mcp");
const SERVER_EXE = binName("nexus-server");
const NODE_EXE = binName("nexus-node");
const EXECUTOR_EXE = binName("nexus-executor");
const CONTROL_FILE = ".tray-control.json";

function defaultStageDir(platform = process.platform) {
  if (platform === "darwin") {
    return path.join(rootDir, "build", "package", "Nexus MCP.app", "Contents", "MacOS");
  }
  return path.join(rootDir, "build", "package");
}

function defaultTargetDir(platform = process.platform) {
  const override = process.env.NEXUS_DEPLOY_TARGET?.trim();
  if (override) return override;
  if (platform === "darwin") {
    return path.join(os.homedir(), "Applications", "Nexus MCP.app", "Contents", "MacOS");
  }
  return path.join(process.env.LOCALAPPDATA ?? "", "Programs", "nexus-mcp");
}

function defaultDataDirFor(targetDir, platform = process.platform) {
  if (platform === "darwin") {
    // 若指向 .app/Contents/MacOS，运行期数据与控制文件统一存放于 Application Support
    if (targetDir.endsWith(path.join("Nexus MCP.app", "Contents", "MacOS"))) {
      return path.join(os.homedir(), "Library", "Application Support", "nexus-mcp");
    }
  }
  return targetDir;
}

function normalizeDirForCompare(dirPath, platform = process.platform) {
  if (!dirPath || !String(dirPath).trim()) return "";
  const resolved = (platform === "win32" ? path.win32 : path).resolve(String(dirPath).trim());
  const trimmed = resolved.replace(/[\\/]+$/, "");
  return platform === "win32" ? trimmed.toLowerCase() : trimmed;
}

/**
 * 判断 Windows 下委托托盘失败后是否必须阻断本地 spawn 回退，防止热切换器落入
 * nexus-executor 的 Windows Job Object（KILL_ON_JOB_CLOSE）并在旧实例退出时被连带树杀。
 *
 * 识别信号：
 * 1) 权威哨兵 `NEXUS_IN_EXECUTOR=1`（由 nexus-executor 在派生 shell 子进程时注入）；
 * 2) 兼容旧版未升级执行层：`NEXUS_MCP_CONFIG` 指向目标运行目录的配置文件（由托盘→主控→执行层透传）。
 */
export function shouldBlockUnsafeLocalWorkerFallback({
  platform = process.platform,
  env = process.env,
  targetDir = "",
  dataDir = "",
  allowUnsafeLocalWorker = false,
} = {}) {
  if (allowUnsafeLocalWorker || platform !== "win32") {
    return false;
  }
  if (String(env?.NEXUS_IN_EXECUTOR ?? "").trim() === "1") {
    return true;
  }
  const cfgPath = String(env?.NEXUS_MCP_CONFIG ?? "").trim();
  if (cfgPath) {
    const cfgDir = normalizeDirForCompare(path.win32.dirname(cfgPath), "win32");
    const targetNorm = normalizeDirForCompare(targetDir, "win32");
    const dataNorm = normalizeDirForCompare(dataDir, "win32");
    if (cfgDir && (cfgDir === dataNorm || cfgDir === targetNorm)) {
      return true;
    }
  }
  return false;
}

export function shouldRetrySpawnWorker({ status = null, errorMessage = "" } = {}) {
  if (status !== null) {
    // 4xx（如 400/403/409）属非瞬态或已触发冷却，严禁盲目重试
    return status >= 500;
  }
  const msg = String(errorMessage).toLowerCase();
  // 仅对连接尚未建立的瞬态错误（如端口切换瞬态 ECONNREFUSED）重试；
  // timeout / ECONNRESET / socket hang up 可能托盘已实际拉起切换器，严禁重试以免触发 409 或并发竞态
  return msg.includes("econnrefused");
}

/**
 * 判断即使在非 nexus-executor 的普通终端下，是否也必须阻断本地 spawn 回退，
 * 避免托盘已实际拉起切换器（409 冷却或已建连后 timeout/ECONNRESET/socket hang up）时再并发拉起第二个 worker 互杀。
 */
export function shouldBlockDuplicateLocalWorkerFallback({ status = null, errorMessage = "" } = {}) {
  if (status === 409) {
    return true;
  }
  if (status !== null) {
    return false;
  }
  const msg = String(errorMessage).trim().toLowerCase();
  if (!msg) {
    return false;
  }
  // 仅明确未建连（ECONNREFUSED）才确认托盘未拉起切换器；其他已建连传输异常一律视为可能已拉起
  return !msg.includes("econnrefused");
}

function parseNonNegativeMs(flag, raw) {
  const value = Number(raw);
  if (!Number.isFinite(value) || value < 0) {
    throw new Error(`${flag} 必须为非负有限数字，实际收到: ${raw}`);
  }
  return value;
}

export function parseArgs(argv) {
  const opts = {
    worker: false,
    dryRun: false,
    skipBuild: false,
    skipSmoke: false,
    allowUnsafeLocalWorker: false,
    targetDir: defaultTargetDir(),
    dataDir: "",
    stageDir: defaultStageDir(),
    delayMs: 1500,
    healthTimeoutMs: 10_000,
    logPath: "",
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--worker") opts.worker = true;
    else if (arg === "--dry-run") opts.dryRun = true;
    else if (arg === "--allow-unsafe-local-worker") opts.allowUnsafeLocalWorker = true;
    else if (arg === "--reuse-stage") {
      opts.skipBuild = true;
      opts.skipSmoke = true;
    } else if (arg === "--skip-build") opts.skipBuild = true;
    else if (arg === "--skip-smoke") opts.skipSmoke = true;
    else if (arg === "--target" && argv[i + 1]) opts.targetDir = path.resolve(argv[++i]);
    else if (arg === "--data-dir" && argv[i + 1]) opts.dataDir = path.resolve(argv[++i]);
    else if (arg === "--stage-dir" && argv[i + 1]) opts.stageDir = path.resolve(argv[++i]);
    else if (arg === "--delay-ms" && argv[i + 1]) {
      opts.delayMs = parseNonNegativeMs("--delay-ms", argv[++i]);
    } else if (arg === "--health-timeout-ms" && argv[i + 1]) {
      opts.healthTimeoutMs = parseNonNegativeMs("--health-timeout-ms", argv[++i]);
    } else if (arg === "--log-path" && argv[i + 1]) opts.logPath = path.resolve(argv[++i]);
    else {
      throw new Error(`未知或缺少参数值的选项: ${arg}`);
    }
  }
  if (!opts.dataDir) {
    opts.dataDir = defaultDataDirFor(opts.targetDir);
  }
  if (!opts.logPath) {
    opts.logPath = path.join(opts.dataDir, "logs", "deploy-hotswap.log");
  }
  return opts;
}

function sha256File(filePath) {
  if (!existsSync(filePath)) return null;
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function appendLog(logPath, message) {
  mkdirSync(path.dirname(logPath), { recursive: true });
  appendFileSync(logPath, `[${new Date().toISOString()}] ${message}\n`, "utf8");
}

function writeLastHotswap(logPath, status, mode, detail) {
  const dir = path.dirname(logPath);
  mkdirSync(dir, { recursive: true });
  const payload = {
    status,
    mode,
    at: new Date().toISOString(),
    detail,
  };
  const target = path.join(dir, "last-hotswap.json");
  const tmp = path.join(dir, `last-hotswap.${process.pid}.tmp`);
  writeFileSync(tmp, JSON.stringify(payload, null, 2), "utf8");
  renameSync(tmp, target);
}

function readMcpPort(targetDir) {
  const envPort = Number(process.env.NEXUS_TRAY_MCP_PORT ?? "");
  if (Number.isInteger(envPort) && envPort > 0) return envPort;
  const cfgPath = path.join(targetDir, "config.json");
  if (!existsSync(cfgPath)) return 8787;
  try {
    const parsed = JSON.parse(readFileSync(cfgPath, "utf8"));
    const port = Number(parsed?.port);
    return Number.isInteger(port) && port > 0 ? port : 8787;
  } catch {
    return 8787;
  }
}

function readControlInfo(targetDir) {
  const file = path.join(targetDir, CONTROL_FILE);
  if (!existsSync(file)) return null;
  try {
    const parsed = JSON.parse(readFileSync(file, "utf8"));
    if (
      typeof parsed?.port === "number" &&
      typeof parsed?.token === "string" &&
      parsed.port > 0 &&
      parsed.token
    ) {
      return parsed;
    }
    return null;
  } catch {
    return null;
  }
}

function requestLoopback(port, method, pathname, headers, bodyText, timeoutMs = 3000) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port,
        method,
        path: pathname,
        agent: false,
        headers: {
          Host: `127.0.0.1:${port}`,
          Connection: "close",
          ...headers,
          ...(bodyText !== undefined
            ? {
                "Content-Type": "application/json",
                "Content-Length": Buffer.byteLength(bodyText),
              }
            : {}),
        },
        timeout: timeoutMs,
      },
      (res) => {
        let data = "";
        res.setEncoding("utf8");
        res.on("data", (chunk) => {
          data += chunk;
        });
        res.on("end", () => resolve({ status: res.statusCode ?? 0, body: data }));
      },
    );
    req.on("timeout", () => req.destroy(new Error("request timeout")));
    req.on("error", reject);
    if (bodyText !== undefined) req.write(bodyText);
    req.end();
  });
}

/** Unix/macOS 原子替换：写同目录临时文件 -> chmod 0o755 -> rename 换出新 inode，防破坏 Mach-O 内核签名缓存 */
export function atomicReplaceFile(src, dst) {
  const dir = path.dirname(dst);
  mkdirSync(dir, { recursive: true });
  const tmp = path.join(dir, `.${path.basename(dst)}.tmp.${process.pid}.${Date.now()}`);
  try {
    copyFileSync(src, tmp);
    if (process.platform !== "win32") {
      chmodSync(tmp, 0o755);
    }
    renameSync(tmp, dst);
  } catch (err) {
    rmSync(tmp, { force: true });
    throw err;
  }
}

async function copyWithRetry(src, dst) {
  let lastErr;
  for (let i = 0; i < 30; i++) {
    try {
      if (process.platform === "win32") {
        copyFileSync(src, dst);
      } else {
        atomicReplaceFile(src, dst);
      }
      return;
    } catch (err) {
      lastErr = err;
      await sleep(150);
    }
  }
  throw lastErr;
}

async function waitForHealth(port, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const resp = await requestLoopback(port, "GET", "/health", {}, undefined, 800);
      if (resp.status === 200) return true;
    } catch {
      // retry
    }
    await sleep(150);
  }
  return false;
}

function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

async function forceKillPid(pid, logPath) {
  if (!pid || !isPidAlive(pid)) return;
  try {
    if (process.platform === "win32") {
      execFileSync("taskkill", ["/PID", String(pid), "/T", "/F"], { windowsHide: true });
    } else {
      process.kill(pid, "SIGTERM");
      await sleep(200);
      if (isPidAlive(pid)) {
        process.kill(pid, "SIGKILL");
      }
    }
    appendLog(logPath, `worker.force_killed pid=${pid}`);
  } catch {
    // ignore
  }
}

function forceKillTargetDirProcessesWin(targetDir, logPath) {
  if (process.platform !== "win32" || !targetDir) return;
  const escapedDir = path.resolve(targetDir).replace(/'/g, "''");
  const ps = [
    `$dir = '${escapedDir}'`,
    "Get-Process nexus-mcp,nexus-server,nexus-node,nexus-executor -ErrorAction SilentlyContinue |",
    "  Where-Object { $_.Path -and $_.Path.StartsWith($dir, [System.StringComparison]::OrdinalIgnoreCase) } |",
    "  ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }",
  ].join(" ");
  for (const shell of ["pwsh.exe", "powershell.exe"]) {
    try {
      execFileSync(shell, ["-NoProfile", "-NonInteractive", "-Command", ps], {
        windowsHide: true,
      });
      appendLog(logPath, `worker.force_killed_target_dir dir=${targetDir} shell=${shell}`);
      return;
    } catch {
      // pwsh.exe 不可用时回退 powershell.exe
    }
  }
}

async function stopRunningTray(dataDir, logPath, targetDir = dataDir) {
  const ctrl = readControlInfo(dataDir);
  if (ctrl && isPidAlive(ctrl.pid)) {
    let quitAccepted = false;
    try {
      const resp = await requestLoopback(
        ctrl.port,
        "POST",
        "/quit",
        { "X-Tray-Token": ctrl.token },
        JSON.stringify({ includeTunnel: false }),
        2000,
      );
      if (resp.status === 200) {
        quitAccepted = true;
        appendLog(logPath, `worker.quit_sent pid=${ctrl.pid} includeTunnel=false`);
      } else {
        appendLog(logPath, `worker.quit_rejected pid=${ctrl.pid} status=${resp.status}`);
      }
    } catch (err) {
      appendLog(logPath, `worker.quit_send_warn err=${err.message}`);
    }
    if (quitAccepted) {
      const deadline = Date.now() + 5000;
      while (Date.now() < deadline) {
        if (!isPidAlive(ctrl.pid)) break;
        await sleep(100);
      }
    }
    if (isPidAlive(ctrl.pid)) {
      await forceKillPid(ctrl.pid, logPath);
    }
  }
  forceKillTargetDirProcessesWin(targetDir, logPath);
}

function spawnDetachedTray(targetDir, dataDir) {
  const trayExe = path.join(targetDir, TRAY_EXE);
  const env = { ...process.env };
  // 显式钉死目标数据目录配置，防止从父进程继承到别处的 NEXUS_MCP_CONFIG
  env.NEXUS_MCP_CONFIG = path.join(dataDir, "config.json");
  delete env.NEXUS_MCP_LOG_DIR;
  delete env.NEXUS_MCP_PORT;
  delete env.NEXUS_MCP_ROOT;
  delete env.NEXUS_MCP_TOKEN;
  delete env.NEXUS_IN_EXECUTOR;
  const child = spawn(trayExe, [], {
    cwd: dataDir,
    env,
    detached: true,
    stdio: "ignore",
    windowsHide: true,
  });
  child.unref();
  return child.pid;
}

async function syncNodeDistAssets(stageDir, targetDir) {
  const stageNode = path.join(stageDir, NODE_EXE);
  if (existsSync(stageNode)) {
    const dstNode = path.join(targetDir, NODE_EXE);
    if (sha256File(stageNode) !== sha256File(dstNode)) {
      await copyWithRetry(stageNode, dstNode);
    }
  }
  const srcDistDir = path.join(stageDir, "node-dist");
  if (!existsSync(srcDistDir)) return;
  const dstDistDir = path.join(targetDir, "node-dist");
  mkdirSync(dstDistDir, { recursive: true });
  for (const entry of readdirSync(srcDistDir, { withFileTypes: true })) {
    if (!entry.isFile() || !entry.name.startsWith("nexus-node-")) continue;
    const src = path.join(srcDistDir, entry.name);
    const dst = path.join(dstDistDir, entry.name);
    if (sha256File(src) !== sha256File(dst)) {
      await copyWithRetry(src, dst);
    }
  }
}

/** 脱离主进程树的独立切换器：支持托盘自身替换 + 10 秒 /health 失败回滚 */
async function runWorker(opts) {
  const { targetDir, dataDir, stageDir, delayMs, healthTimeoutMs, logPath } = opts;
  appendLog(logPath, `worker.start target=${targetDir} data=${dataDir} stage=${stageDir} delayMs=${delayMs}`);
  await sleep(delayMs);

  const files = [TRAY_EXE, SERVER_EXE, NODE_EXE, EXECUTOR_EXE];
  const mcpPort = readMcpPort(dataDir);
  mkdirSync(targetDir, { recursive: true });
  mkdirSync(dataDir, { recursive: true });

  await stopRunningTray(dataDir, logPath, targetDir);
  await sleep(250);

  // 仅备份并替换内容确有变化的文件（跳过哈希一致的大二进制，严格不碰 config.json / oauth-store.json）
  const toReplace = [];
  const backedUp = [];
  for (const name of files) {
    const src = path.join(stageDir, name);
    if (!existsSync(src)) continue;
    const dst = path.join(targetDir, name);
    if (sha256File(src) === sha256File(dst)) continue;
    toReplace.push({ src, dst, name });
    if (existsSync(dst)) {
      const prev = path.join(targetDir, `${name}.prev`);
      await copyWithRetry(dst, prev);
      backedUp.push({ dst, prev, name });
    }
  }

  let newPid = null;
  try {
    for (const item of toReplace) {
      await copyWithRetry(item.src, item.dst);
    }
    await syncNodeDistAssets(stageDir, targetDir);
    newPid = spawnDetachedTray(targetDir, dataDir);
    appendLog(logPath, `worker.spawned_new pid=${newPid} port=${mcpPort}`);

    const healthy = await waitForHealth(mcpPort, healthTimeoutMs);
    if (healthy) {
      writeLastHotswap(logPath, "ok", "detached-worker", `pid=${newPid} port=${mcpPort}`);
      appendLog(logPath, `worker.success port=${mcpPort}`);
      return;
    }
    throw new Error(`新版本在 ${healthTimeoutMs}ms 内未通过 127.0.0.1:${mcpPort}/health 校验`);
  } catch (err) {
    appendLog(logPath, `worker.failed err=${err.message}，开始自动回滚`);
    await stopRunningTray(dataDir, logPath, targetDir);
    if (newPid && isPidAlive(newPid)) {
      await forceKillPid(newPid, logPath);
    }
    await sleep(250);
    for (const item of backedUp) {
      try {
        await copyWithRetry(item.prev, item.dst);
      } catch (restoreErr) {
        appendLog(logPath, `worker.restore_error file=${item.name} err=${restoreErr.message}`);
      }
    }
    if (existsSync(path.join(targetDir, TRAY_EXE))) {
      const restoredPid = spawnDetachedTray(targetDir, dataDir);
      const recoverTimeoutMs = Math.max(healthTimeoutMs, 10_000);
      const recovered = await waitForHealth(mcpPort, recoverTimeoutMs);
      writeLastHotswap(
        logPath,
        recovered ? "rolled_back" : "failed",
        "detached-worker",
        err.message,
      );
      appendLog(logPath, `worker.rollback_done pid=${restoredPid} recovered=${recovered}`);
    } else {
      writeLastHotswap(logPath, "failed", "detached-worker", err.message);
    }
  }
}

async function runMain(opts) {
  if (opts.dryRun) {
    const binaries = [TRAY_EXE, SERVER_EXE, NODE_EXE, EXECUTOR_EXE].map((name) => {
      const stagePath = path.join(opts.stageDir, name);
      const targetPath = path.join(opts.targetDir, name);
      const stageSha256 = sha256File(stagePath);
      const targetSha256 = sha256File(targetPath);
      return {
        name,
        stageExists: Boolean(stageSha256),
        targetExists: Boolean(targetSha256),
        stageSha256,
        targetSha256,
        changed: Boolean(stageSha256) && stageSha256 !== targetSha256,
      };
    });
    const stageTrayHash = binaries[0].stageSha256;
    const targetTrayHash = binaries[0].targetSha256;
    const stageReady = [binaries[0], binaries[1], binaries[3]].every((b) => b.stageExists);
    const ctrl = readControlInfo(opts.dataDir);
    const anyChanged = binaries.some((b) => b.changed);
    const plannedMode = !stageReady
      ? "needs-stage-build"
      : !anyChanged
        ? "noop"
        : ctrl && stageTrayHash && stageTrayHash === targetTrayHash
          ? "in-place"
          : "detached-worker";
    const blockedInExecutor = shouldBlockUnsafeLocalWorkerFallback({
      platform: process.platform,
      env: process.env,
      targetDir: opts.targetDir,
      dataDir: opts.dataDir,
      allowUnsafeLocalWorker: opts.allowUnsafeLocalWorker,
    });
    console.log(
      JSON.stringify(
        {
          ok: true,
          dryRun: true,
          stageReady,
          plannedMode,
          targetDir: opts.targetDir,
          dataDir: opts.dataDir,
          stageDir: opts.stageDir,
          hasTrayControl: Boolean(ctrl),
          controlPort: ctrl?.port ?? null,
          controlPid: typeof ctrl?.pid === "number" ? ctrl.pid : null,
          blockedInExecutor,
          binaries,
        },
        null,
        2,
      ),
    );
    return;
  }

  if (!opts.skipBuild) {
    execSync("npm run package:stage", { cwd: rootDir, stdio: "inherit" });
  }
  if (!opts.skipSmoke) {
    execSync("npm run package:smoke", { cwd: rootDir, stdio: "inherit" });
  }

  for (const name of [TRAY_EXE, SERVER_EXE, EXECUTOR_EXE]) {
    const full = path.join(opts.stageDir, name);
    if (!existsSync(full)) {
      throw new Error(`缺少构建产物: ${full}`);
    }
  }

  const stageTrayHash = sha256File(path.join(opts.stageDir, TRAY_EXE));
  const targetTrayHash = sha256File(path.join(opts.targetDir, TRAY_EXE));
  const ctrl = readControlInfo(opts.dataDir);

  // 路径 A：运行中的托盘存在且托盘 exe 哈希未变 -> 托盘内无缝换核
  if (ctrl && stageTrayHash && stageTrayHash === targetTrayHash) {
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        const resp = await requestLoopback(
          ctrl.port,
          "POST",
          "/hotswap",
          { "X-Tray-Token": ctrl.token },
          JSON.stringify({
            serverPath: path.join(opts.stageDir, SERVER_EXE),
            executorPath: path.join(opts.stageDir, EXECUTOR_EXE),
            delayMs: opts.delayMs,
            healthTimeoutMs: opts.healthTimeoutMs,
          }),
          5000,
        );
        if (resp.status === 202) {
          await syncNodeDistAssets(opts.stageDir, opts.targetDir);
          const payload = JSON.parse(resp.body);
          console.log(
            JSON.stringify({
              ok: true,
              mode: "in-place",
              targetDir: opts.targetDir,
              ...payload,
            }),
          );
          return;
        }
        break;
      } catch {
        if (attempt === 0) await sleep(200);
      }
    }
  }

  // 路径 B：托盘自身哈希变化或尚无运行中的托盘控制端口 -> 脱离进程树切换器
  const workerArgs = [
    __filename,
    "--worker",
    "--target",
    opts.targetDir,
    "--data-dir",
    opts.dataDir,
    "--stage-dir",
    opts.stageDir,
    "--delay-ms",
    String(opts.delayMs),
    "--health-timeout-ms",
    String(opts.healthTimeoutMs),
    "--log-path",
    opts.logPath,
  ];

  // 优先委托运行中的托盘宿主通过 POST /spawn-worker 拉起切换器，彻底跳出 nexus-executor 的 Job Object
  let spawnedByTray = false;
  let spawnByTrayError = "";
  let lastSpawnStatus = null;
  let lastSpawnErrMsg = "";
  let activeCtrl = ctrl;
  for (let attempt = 0; attempt < 3 && !spawnedByTray; attempt += 1) {
    if (attempt > 0) {
      await sleep(250 * attempt);
      activeCtrl = readControlInfo(opts.dataDir) ?? activeCtrl;
    }
    if (!activeCtrl) {
      // 容忍 .tray-control.json 原子替换瞬态，再重试读取一次
      if (attempt === 0) continue;
      break;
    }
    try {
      const resp = await requestLoopback(
        activeCtrl.port,
        "POST",
        "/spawn-worker",
        { "X-Tray-Token": activeCtrl.token },
        JSON.stringify({
          program: process.execPath,
          args: workerArgs,
          cwd: rootDir,
        }),
        3000,
      );
      if (resp.status === 202) {
        spawnedByTray = true;
      } else {
        lastSpawnStatus = resp.status;
        lastSpawnErrMsg = "";
        spawnByTrayError = `HTTP ${resp.status}: ${resp.body.slice(0, 200)}`;
        if (!shouldRetrySpawnWorker({ status: resp.status })) {
          break;
        }
      }
    } catch (err) {
      lastSpawnStatus = null;
      lastSpawnErrMsg = err instanceof Error ? err.message : String(err);
      spawnByTrayError = lastSpawnErrMsg;
      if (!shouldRetrySpawnWorker({ errorMessage: lastSpawnErrMsg })) {
        break;
      }
    }
  }

  if (!spawnedByTray) {
    if (
      shouldBlockDuplicateLocalWorkerFallback({
        status: lastSpawnStatus,
        errorMessage: lastSpawnErrMsg,
      })
    ) {
      throw new Error(
        `委托托盘拉起热切换器返回不确定状态（${spawnByTrayError}），托盘可能已拉起切换器或处于冷却期。` +
          `已阻断本地重复 spawn 以避免并发覆写竞态，请先查看日志确认切换结果：${opts.logPath}`,
      );
    }
    if (
      shouldBlockUnsafeLocalWorkerFallback({
        platform: process.platform,
        env: process.env,
        targetDir: opts.targetDir,
        dataDir: opts.dataDir,
        allowUnsafeLocalWorker: opts.allowUnsafeLocalWorker,
      })
    ) {
      throw new Error(
        `委托托盘拉起热切换器失败（${spawnByTrayError || "control port unreachable"}）。` +
          `当前运行在 nexus-executor 的 Windows Job Object 内，禁止回退本地 spawn（退出旧实例时会连带树杀切换器导致 502），旧实例保持原样未中断。` +
          `请在本机终端执行：npm run deploy:local -- --reuse-stage`,
      );
    }
    const worker = spawn(process.execPath, workerArgs, {
      cwd: rootDir,
      env: { ...process.env },
      detached: true,
      stdio: "ignore",
      windowsHide: true,
    });
    worker.unref();
  }

  console.log(
    JSON.stringify({
      ok: true,
      mode: "detached-worker",
      spawnedByTray,
      queued: true,
      targetDir: opts.targetDir,
      delayMs: opts.delayMs,
      logPath: opts.logPath,
      trayChanged: stageTrayHash !== targetTrayHash,
    }),
  );
}

const isEntrypoint = process.argv[1] && path.resolve(process.argv[1]) === __filename;
if (isEntrypoint) {
  const opts = parseArgs(process.argv.slice(2));
  const runner = opts.worker ? runWorker(opts) : runMain(opts);
  runner.catch((err) => {
    console.error(`deploy-local 失败: ${err.message}`);
    process.exit(1);
  });
}
