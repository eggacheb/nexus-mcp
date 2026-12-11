import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  renameSync,
  statSync,
  unlinkSync,
} from "node:fs";
import path from "node:path";
import { appRoot, dataDir as defaultDataDir, isPackaged } from "./paths.js";

export type LogLevel = "debug" | "info" | "warn" | "error";

export type LogFieldValue = string | number | boolean | null | undefined;

const LEVEL_RANK: Record<LogLevel, number> = {
  debug: 10,
  info: 20,
  warn: 30,
  error: 40,
};

const LEVEL_TAG: Record<LogLevel, string> = {
  debug: "DEBUG",
  info: "INFO",
  warn: "WARN",
  error: "ERROR",
};

/** 进程内环形缓冲容量；支持 /api/logs 查询最近 1000 行，面板默认取最近 200 行 */
const CAPACITY = 1000;
/** 单日志文件默认 10 MB 切分滚动 */
const DEFAULT_MAX_FILE_BYTES = 10 * 1024 * 1024;
/** 日志目录最多保留的文件数 */
const DEFAULT_MAX_FILES = 10;
/** 仅清理本服务产出的滚动日志文件，不碰目录里其他文件 */
const LOG_FILE_PATTERN = /^nexus-mcp-\d{4}-\d{2}-\d{2}(?:\.\d+)?\.log$/;

export interface LoggerOptions {
  level?: LogLevel;
  /** 传 null 表示关闭磁盘落盘；传字符串表示落盘到指定目录；省略则保持现状 */
  logDir?: string | null;
  maxFileBytes?: number;
  maxFiles?: number;
  getSecret?: () => string;
  /** 动态获取多密钥列表（与 getSecret / extraSecret 合并去重、按长度降序脱敏） */
  getSecrets?: () => string[];
  now?: () => Date;
  writeStderr?: (line: string) => void;
  resetRing?: boolean;
}

const lines: string[] = [];

let currentLevel: LogLevel = "info";
let currentLogDir: string | null = null;
let currentMaxFileBytes = DEFAULT_MAX_FILE_BYTES;
let currentMaxFiles = DEFAULT_MAX_FILES;
let currentGetSecret: () => string = () => "";
let currentGetSecrets: () => string[] = () => [];
let currentNow: () => Date = () => new Date();
let currentWriteStderr: (line: string) => void = (line) => console.error(line);
/** 缓存当前活跃日志文件路径与字节数，避免每条日志都做 mkdirSync + existsSync + statSync */
let trackedLogPath: string | null = null;
let trackedLogSize = 0;

/**
 * 解析服务日志目录，严格按优先级：
 * 1. NEXUS_MCP_LOG_DIR 环境变量
 * 2. 显式设置 NEXUS_MCP_CONFIG 时落 <配置所在目录>/logs/
 * 3. 开发态落 <仓库根>/.scratch/logs/
 * 4. 打包版落 <数据目录>/logs/（Windows 为 exe 同目录，macOS 为 ~/Library/Application Support/nexus-mcp/）
 */
export function resolveLogDir(options?: {
  env?: NodeJS.ProcessEnv;
  packaged?: boolean;
  rootDir?: string;
  dataDir?: string;
}): string {
  const env = options?.env ?? process.env;
  const packaged = options?.packaged ?? isPackaged;
  const rootDir = options?.rootDir ?? appRoot;
  const packagedDataDir = options?.dataDir ?? options?.rootDir ?? defaultDataDir;

  const envLogDir = env.NEXUS_MCP_LOG_DIR?.trim();
  if (envLogDir) return path.resolve(envLogDir);

  const envConfig = env.NEXUS_MCP_CONFIG?.trim();
  if (envConfig) return path.join(path.dirname(path.resolve(envConfig)), "logs");

  return packaged ? path.join(packagedDataDir, "logs") : path.join(rootDir, ".scratch", "logs");
}

/** 配置日志器（启动、配置重载或测试注入时调用） */
export function configureLogger(options: LoggerOptions): void {
  if (options.level !== undefined) currentLevel = options.level;
  if (options.logDir !== undefined) {
    currentLogDir = options.logDir;
    trackedLogPath = null;
    trackedLogSize = 0;
  }
  if (options.maxFileBytes !== undefined) currentMaxFileBytes = options.maxFileBytes;
  if (options.maxFiles !== undefined) currentMaxFiles = options.maxFiles;
  if (options.getSecret !== undefined) currentGetSecret = options.getSecret;
  if (options.getSecrets !== undefined) currentGetSecrets = options.getSecrets;
  if (options.now !== undefined) currentNow = options.now;
  if (options.writeStderr !== undefined) currentWriteStderr = options.writeStderr;
  if (options.resetRing) lines.length = 0;

  if (currentLogDir) {
    try {
      mkdirSync(currentLogDir, { recursive: true });
      pruneLogFiles(currentLogDir, currentMaxFiles);
    } catch {
      // 落盘初始化失败不拦着服务启动，退回 stderr + 内存环
    }
  }
}

export function setLogLevel(level: LogLevel): void {
  currentLevel = level;
}

export function getLogLevel(): LogLevel {
  return currentLevel;
}

const NON_CREDENTIAL_HEADERS: ReadonlySet<string> = new Set([
  "accept",
  "accept-encoding",
  "accept-language",
  "content-type",
  "user-agent",
  "cache-control",
  "pragma",
  "origin",
  "referer",
  "x-request-id",
  "x-correlation-id",
]);

const MIN_UPSTREAM_SECRET_LENGTH = 6;

export interface SecretConfigSource {
  token?: string;
  upstreams?: Record<string, { url?: string; headers?: Record<string, string> }>;
}

/**
 * 从当前配置动态收集全部需脱敏密钥（主 token + 上游 URL 查询串值 + 上游敏感 headers 原值与 Bearer 裸令牌），
 * 跳过非凭证头与 < 6 字符短值避免误伤时间戳或状态码。
 */
export function collectConfigSecrets(config: SecretConfigSource): string[] {
  const secrets = new Set<string>();
  if (config.token) {
    secrets.add(config.token);
  }
  if (config.upstreams) {
    for (const upstream of Object.values(config.upstreams)) {
      if (!upstream) continue;
      if (upstream.url) {
        try {
          const parsed = new URL(upstream.url);
          for (const rawValue of parsed.searchParams.values()) {
            const trimmed = rawValue.trim();
            if (trimmed.length >= MIN_UPSTREAM_SECRET_LENGTH) {
              secrets.add(trimmed);
              secrets.add(encodeURIComponent(trimmed));
            }
          }
          if (parsed.search.length > 1) {
            for (const part of parsed.search.slice(1).split("&")) {
              const eqIdx = part.indexOf("=");
              const rawSegment = (eqIdx >= 0 ? part.slice(eqIdx + 1) : part).trim();
              if (rawSegment.length >= MIN_UPSTREAM_SECRET_LENGTH) {
                secrets.add(rawSegment);
              }
            }
          }
        } catch {
          // 忽略非法 URL，避免阻断其他密钥收集
        }
      }
      if (!upstream.headers) continue;
      for (const [headerName, rawValue] of Object.entries(upstream.headers)) {
        if (NON_CREDENTIAL_HEADERS.has(headerName.toLowerCase())) continue;
        const trimmed = rawValue.trim();
        if (trimmed.length >= MIN_UPSTREAM_SECRET_LENGTH) {
          secrets.add(trimmed);
        }
        const bearerMatch = /^Bearer\s+(.+)$/i.exec(trimmed);
        const bare = bearerMatch?.[1]?.trim();
        if (bare && bare.length >= MIN_UPSTREAM_SECRET_LENGTH) {
          secrets.add(bare);
        }
      }
    }
  }
  return Array.from(secrets);
}

/** 写日志前剥离 URL 的查询串、fragment 与内嵌凭据 */
export function sanitizeUrlForLog(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    parsed.username = "";
    parsed.password = "";
    parsed.search = "";
    parsed.hash = "";
    return parsed.toString();
  } catch {
    return rawUrl.split(/[?#]/, 1)[0] ?? rawUrl;
  }
}

/** 清理上游日志与错误文本，确保不出现 "Authorization" 字样（不区分大小写） */
export function sanitizeErrorText(text: string): string {
  return text.replace(/authorization/gi, "auth-header");
}

/** 抹除文本中的配置令牌、上游密钥、临时媒体链令牌以及 TOKEN= / PASSWORD= / SECRET= / KEY= / Bearer 形态 */
export function redactText(text: string, secret?: string): string {
  let result = text;
  const secretSet = new Set<string>();
  const primarySecret = currentGetSecret();
  if (primarySecret) secretSet.add(primarySecret);
  for (const s of currentGetSecrets()) {
    if (s) secretSet.add(s);
  }
  if (secret) secretSet.add(secret);

  if (secretSet.size > 0) {
    const sorted = Array.from(secretSet).sort((a, b) => b.length - a.length);
    for (const item of sorted) {
      result = result.split(item).join("***");
    }
  }
  result = result.replace(/\b(Bearer)\s+[A-Za-z0-9._~+/=-]+/gi, "$1 ***");
  result = result.replace(
    /\b([A-Za-z0-9_]*?(?:TOKEN|PASSWORD|SECRET|KEY))\s*=\s*(?:"[^"]*"|'[^']*'|[^\s"'&;]+)/gi,
    "$1=***",
  );
  // 仅在行首、空白、引号、等号、冒号、左括号或完整 origin 后脱敏 /media/<token>，避免误伤 docs/media/diagram.png 等沙箱相对路径
  result = result.replace(
    /(^|[\s"'=(:]|https?:\/\/[^/\s]+)\/media\/[A-Za-z0-9_-]+/g,
    "$1/media/***",
  );
  return result;
}

/** 压缩换行、先脱敏再截断到 maxChars，供工具摘要复用 */
export function summarizeText(text: string, maxChars: number, secret?: string): string {
  const singleLine = redactText(text, secret).replace(/[\r\n]+/g, " ").trim();
  if (singleLine.length <= maxChars) return singleLine;
  const truncated = `${singleLine.slice(0, Math.max(0, maxChars - 1))}…`;
  return redactText(truncated, secret);
}

function formatFieldValue(value: string | number | boolean): string {
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  const singleLine = redactText(value).replace(/[\r\n]+/g, " ");
  if (singleLine === "") return '""';
  if (/\s/.test(singleLine)) {
    return JSON.stringify(singleLine);
  }
  return singleLine;
}

function formatFields(fields?: Record<string, LogFieldValue>): string {
  if (!fields) return "";
  const parts: string[] = [];
  for (const [key, value] of Object.entries(fields)) {
    if (value === undefined || value === null) continue;
    parts.push(`${key}=${formatFieldValue(value)}`);
  }
  return parts.join(" ");
}

function utcDateKey(date: Date): string {
  return date.toISOString().slice(0, 10);
}

function nextRotatedPath(dir: string, dateKey: string): string {
  for (let index = 1; ; index += 1) {
    const candidate = path.join(dir, `nexus-mcp-${dateKey}.${index}.log`);
    if (!existsSync(candidate)) return candidate;
  }
}

function pruneLogFiles(dir: string, maxFiles: number, keepFileName?: string): void {
  if (maxFiles < 1) return;
  let entries: string[];
  try {
    entries = readdirSync(dir).filter((name) => LOG_FILE_PATTERN.test(name));
  } catch {
    return;
  }
  if (entries.length <= maxFiles) return;

  const stats = entries
    .map((name) => {
      const fullPath = path.join(dir, name);
      try {
        return { name, fullPath, mtimeMs: statSync(fullPath).mtimeMs };
      } catch {
        return null;
      }
    })
    .filter((item): item is { name: string; fullPath: string; mtimeMs: number } => item !== null);

  // 最新修改的排在前面；同一毫秒内按文件名降序保证稳定
  stats.sort((a, b) => {
    if (b.mtimeMs !== a.mtimeMs) return b.mtimeMs - a.mtimeMs;
    return b.name.localeCompare(a.name);
  });

  const kept = new Set<string>();
  if (keepFileName) kept.add(keepFileName);
  for (const item of stats) {
    if (kept.size >= maxFiles) break;
    kept.add(item.name);
  }

  for (const item of stats) {
    if (!kept.has(item.name)) {
      try {
        unlinkSync(item.fullPath);
      } catch {
        // 清理失败不影响主流程
      }
    }
  }
}

function writeLineToDisk(dir: string, date: Date, line: string): void {
  const dateKey = utcDateKey(date);
  const activeName = `nexus-mcp-${dateKey}.log`;
  const activePath = path.join(dir, activeName);
  const payload = `${line}\n`;
  const payloadBytes = Buffer.byteLength(payload, "utf8");

  try {
    let shouldPrune = false;
    if (trackedLogPath !== activePath) {
      mkdirSync(dir, { recursive: true });
      if (existsSync(activePath)) {
        trackedLogSize = statSync(activePath).size;
      } else {
        trackedLogSize = 0;
        shouldPrune = true;
      }
      trackedLogPath = activePath;
    }
    if (trackedLogSize > 0 && trackedLogSize + payloadBytes > currentMaxFileBytes) {
      const rotated = nextRotatedPath(dir, dateKey);
      renameSync(activePath, rotated);
      trackedLogSize = 0;
      shouldPrune = true;
    }
    try {
      appendFileSync(activePath, payload, "utf8");
    } catch {
      // 目录或文件被外部移除时重建一次再补写
      mkdirSync(dir, { recursive: true });
      appendFileSync(activePath, payload, "utf8");
      trackedLogSize = 0;
    }
    trackedLogSize += payloadBytes;
    if (shouldPrune) {
      pruneLogFiles(dir, currentMaxFiles, activeName);
    }
  } catch {
    trackedLogPath = null;
    trackedLogSize = 0;
    // 写盘失败静默降级，保证服务继续运行
  }
}

/** 写入一条结构化服务日志：三处（stderr / 内存环 / 磁盘）共用同一阈值与脱敏规则 */
export function logEvent(
  level: LogLevel,
  event: string,
  fields?: Record<string, LogFieldValue>,
  message?: string,
): void {
  if (LEVEL_RANK[level] < LEVEL_RANK[currentLevel]) return;

  const date = currentNow();
  const fieldText = formatFields(fields);
  const msgText = message ? message.replace(/[\r\n]+/g, " ").trim() : "";
  const tail = [fieldText, msgText].filter(Boolean).join(" ");
  const rawLine = `${date.toISOString()} [${LEVEL_TAG[level]}] [${event}]${tail ? ` ${tail}` : ""}`;
  const line = redactText(rawLine);

  lines.push(line);
  if (lines.length > CAPACITY) lines.splice(0, lines.length - CAPACITY);

  currentWriteStderr(`[nexus-mcp] ${line}`);
  if (currentLogDir) {
    writeLineToDisk(currentLogDir, date, line);
  }
}

export function logDebug(event: string, fields?: Record<string, LogFieldValue>, message?: string): void {
  logEvent("debug", event, fields, message);
}

export function logInfo(event: string, fields?: Record<string, LogFieldValue>, message?: string): void {
  logEvent("info", event, fields, message);
}

export function logWarn(event: string, fields?: Record<string, LogFieldValue>, message?: string): void {
  logEvent("warn", event, fields, message);
}

export function logError(event: string, fields?: Record<string, LogFieldValue>, message?: string): void {
  logEvent("error", event, fields, message);
}

/** 兼容旧调用的简易日志入口（INFO 级 service 事件） */
export function log(message: string): void {
  logEvent("info", "service", undefined, message);
}

export interface LogQueryOptions {
  level?: LogLevel;
  limit?: number;
  q?: string;
}

const LINE_LEVEL_PATTERN = /\s\[(DEBUG|INFO|WARN|ERROR)\]\s/;

function lineLevelRank(line: string): number | null {
  const raw = LINE_LEVEL_PATTERN.exec(line)?.[1];
  if (!raw) return null;
  const tag = raw.toLowerCase() as LogLevel;
  return LEVEL_RANK[tag] ?? null;
}

/** 面板默认取最近 100 行（兼容旧调用） */
export function recentLogs(count = 100): string[] {
  return lines.slice(-count);
}

export function parseLogLevel(raw: string): LogLevel | null {
  const normalized = raw.trim().toLowerCase();
  if (
    normalized === "debug" ||
    normalized === "info" ||
    normalized === "warn" ||
    normalized === "error"
  ) {
    return normalized;
  }
  return null;
}

/** 按最低等级、关键字与条数上限查询内存服务日志环（默认返回末尾 200 行） */
export function queryLogs(options?: LogQueryOptions): string[] {
  const minRank = options?.level ? LEVEL_RANK[options.level] : null;
  const needle = options?.q?.trim().toLowerCase() || "";
  const limit = Math.max(1, Math.min(CAPACITY, options?.limit ?? 200));

  let filtered = lines;
  if (minRank !== null || needle) {
    filtered = lines.filter((line) => {
      if (minRank !== null) {
        const rank = lineLevelRank(line);
        if (rank === null || rank < minRank) return false;
      }
      if (needle && !line.toLowerCase().includes(needle)) return false;
      return true;
    });
  }
  return filtered.slice(-limit);
}
