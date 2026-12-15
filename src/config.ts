import { randomBytes } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { dataDir, isPackaged } from "./paths.js";
import { log } from "./log.js";
import type { LogLevel } from "./log.js";
import {
  validateShellForPlatform,
  type ConfiguredShellKind,
} from "./shell.js";
import {
  VALID_INGRESS_MODES,
  VALID_LOG_LEVELS,
  VALID_TUNNEL_MODES,
  normalizeAllowedPaths,
  normalizeCommandPolicy,
  normalizePositiveInt,
  normalizePublicUrl,
  normalizeTargets,
  normalizeTunnel,
  normalizeUpstreamMedia,
  normalizeUpstreams,
} from "./config/normalizeEntities.js";
import type {
  AppConfig,
  IngressMode,
  TunnelMode,
} from "./config/types.js";

export * from "./config/types.js";
export {
  normalizeAllowedPaths,
  normalizeCommandPolicy,
  normalizePositiveInt,
  normalizePublicUrl,
  normalizeTargetConfig,
  normalizeTargets,
  normalizeUpstreamConfig,
  normalizeUpstreamHeaders,
  normalizeUpstreamMedia,
  normalizeUpstreamUrl,
  normalizeUpstreams,
  validateTargetId,
  validateUpstreamId,
} from "./config/normalizeEntities.js";

const DEFAULTS: Omit<AppConfig, "root" | "panelPort" | "commandPolicy"> = {
  transport: "http",
  // 与已有的 cloudflared 隧道配置保持一致（nexus.example.com → 127.0.0.1:8787），
  // 这样接管时隧道配置不需要改动。
  port: 8787,
  token: "",
  shell: "auto",
  maxOutputBytes: 64 * 1024,
  defaultTimeoutMs: 45_000,
  logLevel: "info",
  ingressMode: "google",
};

/**
 * 配置文件位置：环境变量 NEXUS_MCP_CONFIG 显式指定优先，
 * 否则取默认数据目录（Windows 打包态是 exe 同目录，macOS 打包态是 ~/Library/Application Support/nexus-mcp/，开发态是仓库根）。
 */
export function configFilePath(): string {
  const override = process.env.NEXUS_MCP_CONFIG;
  if (override && override.trim()) return path.resolve(override);
  return path.join(dataDir, "config.json");
}

/** 没配 root 时的沙箱根：打包版固定为数据目录下的 workspace，开发态沿用当前目录 */
function defaultRoot(): string {
  if (!isPackaged) return process.cwd();
  const workspace = path.join(dataDir, "workspace");
  try {
    mkdirSync(workspace, { recursive: true });
  } catch (error) {
    // 目录建不出来（只读安装位置之类）也别拦着服务起来，第一次 read/write 会报真因
    log(`创建 workspace 失败（${workspace}）：${(error as Error).message}`);
  }
  return workspace;
}

/**
 * 首次运行（没有 config.json）生成默认配置：令牌随机，用户照着填进云端连接器。
 * 写盘失败不拦着服务起来，退回相同的内置值继续跑。
 */
function writePrivateJsonFile(file: string, content: string): void {
  const dir = path.dirname(file);
  mkdirSync(dir, { recursive: true });
  const tmp = `${file}.tmp.${process.pid}.${Date.now()}`;
  try {
    writeFileSync(tmp, content, { encoding: "utf8", mode: 0o600 });
    if (process.platform !== "win32") {
      try {
        chmodSync(tmp, 0o600);
      } catch {
        // ignore
      }
    }
    let lastErr: unknown;
    const maxAttempts = process.platform === "win32" ? 5 : 1;
    for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
      try {
        renameSync(tmp, file);
        lastErr = undefined;
        break;
      } catch (err) {
        const code = (err as NodeJS.ErrnoException).code;
        if (
          attempt + 1 < maxAttempts &&
          (code === "EPERM" || code === "EACCES" || code === "EBUSY")
        ) {
          lastErr = err;
          Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 30);
          continue;
        }
        throw err;
      }
    }
    if (lastErr) throw lastErr;
  } catch (error) {
    try {
      rmSync(tmp, { force: true });
    } catch {
      // ignore
    }
    throw error;
  }
}

function writeInitialConfig(file: string): Partial<AppConfig> {
  const initial: Partial<AppConfig> = {
    root: defaultRoot(),
    transport: DEFAULTS.transport,
    port: DEFAULTS.port,
    panelPort: DEFAULTS.port + 1,
    token: randomBytes(16).toString("hex"),
    shell: DEFAULTS.shell,
    maxOutputBytes: DEFAULTS.maxOutputBytes,
    defaultTimeoutMs: DEFAULTS.defaultTimeoutMs,
    commandPolicy: { allow: [], deny: [], onUnmatched: "deny" },
  };
  try {
    writePrivateJsonFile(file, `${JSON.stringify(initial, null, 2)}\n`);
    log(`首次运行，已生成默认配置: ${file}`);
    log(`访问令牌（token 字段）：${initial.token} —— 填进云端连接器的 Bearer 令牌，之后可在该文件里改`);
  } catch (error) {
    log(`默认配置写入失败（${file}）：${(error as Error).message}，本次按内置默认值运行`);
  }
  return initial;
}

/** 日志等级校验（loadConfig 与面板快捷设置同源复用） */
export function normalizeLogLevel(value: unknown, sourceLabel = "config.json 的 logLevel"): LogLevel {
  if (typeof value !== "string" || !VALID_LOG_LEVELS.has(value)) {
    throw new Error(
      `${sourceLabel} 只支持 "debug" / "info" / "warn" / "error"，收到 ${JSON.stringify(value)}`,
    );
  }
  return value as LogLevel;
}

/** 隧道公网地址校验：允许省略或置空，非空时不得包含空白字符 */
export function normalizeTunnelUrl(value: unknown): string | undefined {
  if (value === undefined || value === null) return undefined;
  if (typeof value !== "string") {
    throw new Error("config.json 的 tunnelUrl 必须是字符串");
  }
  const trimmed = value.trim();
  if (!trimmed) return undefined;
  if (/\s/.test(trimmed)) {
    throw new Error("config.json 的 tunnelUrl 不能包含空白字符");
  }
  return trimmed;
}

/** 隧道渠道模式校验：省略时按 config.tunnel 是否存在向后兼容推导 */
export function normalizeTunnelMode(value: unknown): TunnelMode | undefined {
  if (value === undefined || value === null || value === "") return undefined;
  if (typeof value !== "string" || !VALID_TUNNEL_MODES.has(value)) {
    throw new Error(
      `config.json 的 tunnelMode 只支持 "none" / "quick" / "tailscale" / "named"，收到 ${JSON.stringify(value)}`,
    );
  }
  return value as TunnelMode;
}

/** 入口门禁模式校验（loadConfig 与面板快捷设置同源复用） */
export function normalizeIngressMode(value: unknown, sourceLabel = "config.json 的 ingressMode"): IngressMode {
  if (typeof value !== "string" || !VALID_INGRESS_MODES.has(value)) {
    throw new Error(`${sourceLabel} 只支持 "google" / "any"，收到 ${JSON.stringify(value)}`);
  }
  return value as IngressMode;
}

/** 生效中的单通道模式：老用户未写 tunnelMode 但已有 tunnel 段时默认保持 named */
export function effectiveTunnelMode(config: Pick<AppConfig, "tunnelMode" | "tunnel">): TunnelMode {
  if (config.tunnelMode) return config.tunnelMode;
  return config.tunnel ? "named" : "none";
}

/** 原地替换共享 AppConfig 的全部键，清理磁盘配置中已删除的可选字段（如 tunnelUrl / tunnel） */
export function replaceConfigInPlace(target: AppConfig, next: AppConfig): void {
  for (const key of Object.keys(target) as Array<keyof AppConfig>) {
    delete target[key];
  }
  Object.assign(target, next);
}

/** shell 配置在启动时校验，坏了直接不让服务起来；面板快捷设置保存前也走这道校验 */
export function validateShell(shell: unknown): asserts shell is ConfiguredShellKind {
  validateShellForPlatform(shell);
}

function normalizePort(value: unknown, field: string, fallback: number): number {
  if (value === undefined) return fallback;
  if (typeof value !== "number" || !Number.isInteger(value) || value < 1 || value > 65535) {
    throw new Error(`config.json 的 ${field} 必须是 1-65535 的整数`);
  }
  return value;
}

function normalizeToken(value: unknown, sourceLabel: string): string {
  if (typeof value !== "string") {
    throw new Error(`${sourceLabel} 的 token 必须是字符串`);
  }
  if (value === "") return "";
  if (/\s/.test(value)) {
    throw new Error(`${sourceLabel} 的 token 不能包含空白字符（本机免鉴权请设为空字符串 ""）`);
  }
  return value;
}

/**
 * 读配置。优先级：环境变量 > 可执行文件同目录的 config.json > 内置默认。
 * 文件不存在时先按默认值生成一份，不让首次运行直接崩。
 */
export function loadConfig(): AppConfig {
  const file = configFilePath();
  let raw: Record<string, unknown> = {};

  if (existsSync(file)) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(readFileSync(file, "utf8"));
    } catch (err) {
      throw new Error(`config.json 解析失败 (${file}): ${(err as Error).message}`);
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      throw new Error(`config.json 顶层必须是 JSON 对象 (${file})`);
    }
    raw = parsed as Record<string, unknown>;
  } else {
    raw = writeInitialConfig(file) as Record<string, unknown>;
  }

  if (raw.root !== undefined && (typeof raw.root !== "string" || !raw.root.trim())) {
    throw new Error("config.json 的 root 必须是非空字符串");
  }
  if (raw.transport !== undefined && raw.transport !== "http" && raw.transport !== "stdio") {
    throw new Error(`config.json 的 transport 只支持 "http" 或 "stdio"，收到 ${JSON.stringify(raw.transport)}`);
  }
  const fileToken =
    raw.token !== undefined ? normalizeToken(raw.token, "config.json") : DEFAULTS.token;

  // 环境变量只认非空值：空串按未设置处理，避免 PowerShell 里 `$env:X=""` 的误伤
  const envRoot = process.env.NEXUS_MCP_ROOT?.trim();
  const rawEnvToken = process.env.NEXUS_MCP_TOKEN;
  const token =
    rawEnvToken !== undefined && rawEnvToken !== ""
      ? normalizeToken(rawEnvToken, "环境变量 NEXUS_MCP_TOKEN")
      : fileToken;
  const rawEnvPort = process.env.NEXUS_MCP_PORT?.trim();

  const root = path.resolve(envRoot || (raw.root as string | undefined) || defaultRoot());
  const port = rawEnvPort
    ? normalizePort(Number(rawEnvPort), "NEXUS_MCP_PORT", DEFAULTS.port)
    : normalizePort(raw.port, "port", DEFAULTS.port);
  if (raw.panelPort === undefined && port >= 65535) {
    throw new Error(
      "config.json 的 port 为 65535 时无法自动推导 panelPort（port + 1 越界），请显式指定 1-65534 的 panelPort",
    );
  }
  const panelPort = normalizePort(raw.panelPort, "panelPort", port + 1);
  if (panelPort === port) {
    throw new Error(`config.json 的 port 与 panelPort 不能相同（均为 ${port}）`);
  }
  const shell = raw.shell ?? DEFAULTS.shell;
  validateShell(shell);
  const maxOutputBytes =
    raw.maxOutputBytes !== undefined
      ? normalizePositiveInt(raw.maxOutputBytes, "maxOutputBytes")
      : DEFAULTS.maxOutputBytes;
  const defaultTimeoutMs =
    raw.defaultTimeoutMs !== undefined
      ? normalizePositiveInt(raw.defaultTimeoutMs, "defaultTimeoutMs")
      : DEFAULTS.defaultTimeoutMs;
  const fileLogLevel =
    raw.logLevel !== undefined ? normalizeLogLevel(raw.logLevel) : DEFAULTS.logLevel;
  const rawEnvLogLevel = process.env.NEXUS_MCP_LOG_LEVEL?.trim();
  const logLevel = rawEnvLogLevel
    ? normalizeLogLevel(rawEnvLogLevel, "环境变量 NEXUS_MCP_LOG_LEVEL")
    : fileLogLevel;
  const ingressMode =
    raw.ingressMode !== undefined ? normalizeIngressMode(raw.ingressMode) : DEFAULTS.ingressMode;
  const tunnelUrl = normalizeTunnelUrl(raw.tunnelUrl);
  const tailscaleUrl = normalizeTunnelUrl(raw.tailscaleUrl);
  const tunnelMode = normalizeTunnelMode(raw.tunnelMode);
  const tunnel = normalizeTunnel(raw.tunnel);
  const upstreams = normalizeUpstreams(raw.upstreams);
  const upstreamMedia = normalizeUpstreamMedia(raw.upstreamMedia);
  const targets = normalizeTargets(raw.targets);
  const allowedPaths = normalizeAllowedPaths(raw.allowedPaths);
  let requireTargetBinding: boolean | undefined;
  if (raw.requireTargetBinding !== undefined) {
    if (typeof raw.requireTargetBinding !== "boolean") {
      throw new Error("config.json 的 requireTargetBinding 必须是布尔值");
    }
    requireTargetBinding = raw.requireTargetBinding;
  }
  const publicUrl = normalizePublicUrl(raw.publicUrl);

  return {
    root,
    transport: raw.transport === "stdio" ? "stdio" : DEFAULTS.transport,
    port,
    panelPort,
    token,
    shell,
    maxOutputBytes,
    defaultTimeoutMs,
    logLevel,
    ingressMode,
    commandPolicy: normalizeCommandPolicy(raw.commandPolicy),
    ...(tunnelUrl ? { tunnelUrl } : {}),
    ...(tailscaleUrl ? { tailscaleUrl } : {}),
    ...(tunnelMode ? { tunnelMode } : {}),
    ...(tunnel ? { tunnel } : {}),
    ...(upstreams ? { upstreams } : {}),
    ...(upstreamMedia ? { upstreamMedia } : {}),
    ...(targets ? { targets } : {}),
    ...(allowedPaths ? { allowedPaths } : {}),
    ...(requireTargetBinding !== undefined ? { requireTargetBinding } : {}),
    ...(publicUrl ? { publicUrl } : {}),
  };
}

/** 把当前配置写回 config.json，保留文件里本程序不认识的键 */
export function saveConfig(config: AppConfig): void {
  const file = configFilePath();
  let raw: Record<string, unknown> = {};
  if (existsSync(file)) {
    try {
      raw = JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown>;
    } catch {
      raw = {};
    }
  }

  const next: Record<string, unknown> = {
    ...raw,
    root: config.root,
    transport: config.transport,
    port: config.port,
    panelPort: config.panelPort,
    token: config.token,
    shell: config.shell,
    maxOutputBytes: config.maxOutputBytes,
    defaultTimeoutMs: config.defaultTimeoutMs,
    logLevel: config.logLevel,
    ingressMode: config.ingressMode,
    commandPolicy: config.commandPolicy,
  };
  // 可选键：配置里已不存在时要把旧键从文件里清掉，否则 {...raw} 会把它一直带着
  if (config.tunnelUrl) next.tunnelUrl = config.tunnelUrl;
  else delete next.tunnelUrl;
  if (config.tailscaleUrl) next.tailscaleUrl = config.tailscaleUrl;
  else delete next.tailscaleUrl;
  if (config.tunnelMode) next.tunnelMode = config.tunnelMode;
  else delete next.tunnelMode;
  if (config.tunnel) next.tunnel = config.tunnel;
  else delete next.tunnel;
  if (config.upstreams && Object.keys(config.upstreams).length > 0) {
    next.upstreams = config.upstreams;
  } else {
    delete next.upstreams;
  }
  if (config.upstreamMedia) {
    next.upstreamMedia = config.upstreamMedia;
  } else {
    delete next.upstreamMedia;
  }
  if (config.targets && Object.keys(config.targets).length > 0) {
    next.targets = config.targets;
  } else {
    delete next.targets;
  }
  if (config.allowedPaths && config.allowedPaths.length > 0) {
    next.allowedPaths = config.allowedPaths;
  } else {
    delete next.allowedPaths;
  }
  if (typeof config.requireTargetBinding === "boolean") {
    next.requireTargetBinding = config.requireTargetBinding;
  } else {
    delete next.requireTargetBinding;
  }
  if (config.publicUrl) {
    next.publicUrl = config.publicUrl;
  } else {
    delete next.publicUrl;
  }

  writePrivateJsonFile(file, `${JSON.stringify(next, null, 2)}\n`);
}
