import { randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { dataDir, isPackaged } from "./paths.js";
import { log } from "./log.js";
import type { LogLevel } from "./log.js";
import { isLoopbackUrl } from "./proxy.js";
import {
  validateShellForPlatform,
  type ConfiguredShellKind,
  type ShellKind,
} from "./shell.js";

export type { LogLevel } from "./log.js";
export { gitBashPath, type ShellKind } from "./shell.js";
export type TunnelMode = "none" | "quick" | "tailscale" | "named";
export type IngressMode = "google" | "any";
export type UpstreamTransport = "streamable-http" | "sse";

const VALID_LOG_LEVELS: ReadonlySet<string> = new Set<LogLevel>(["debug", "info", "warn", "error"]);
const VALID_TUNNEL_MODES: ReadonlySet<string> = new Set<TunnelMode>(["none", "quick", "tailscale", "named"]);
const VALID_INGRESS_MODES: ReadonlySet<string> = new Set<IngressMode>(["google", "any"]);
const VALID_UPSTREAM_TRANSPORTS: ReadonlySet<string> = new Set<UpstreamTransport>([
  "streamable-http",
  "sse",
]);
const UPSTREAM_ID_RE = /^[a-zA-Z0-9_-]{1,32}$/;
const TARGET_ID_RE = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$/;
const MAX_TARGET_LABEL_CHARS = 120;
const HTTP_HEADER_NAME_RE = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const HTTP_HEADER_VALUE_RE = /^[\t\x20-\x7E]*$/;
const RESERVED_UPSTREAM_HEADERS: ReadonlySet<string> = new Set([
  "host",
  "content-length",
  "transfer-encoding",
  "connection",
  "content-type",
  "accept",
  "mcp-session-id",
  "mcp-protocol-version",
  "last-event-id",
]);
const MAX_UPSTREAM_HEADERS = 32;
const MAX_UPSTREAM_HEADER_NAME_BYTES = 256;
const MAX_UPSTREAM_HEADER_VALUE_BYTES = 4096;
const MAX_UPSTREAM_HEADERS_TOTAL_BYTES = 16 * 1024;
const MAX_UPSTREAM_PREFIX_CHARS = 24;
const MAX_UPSTREAM_DESCRIPTION_HINT_CHARS = 200;

export interface CommandPolicyConfig {
  /** 白名单：通配模式（如 "git push *"），非空时启用白名单 */
  allow: string[];
  /** 黑名单：通配模式，命中即拒绝 */
  deny: string[];
  /** 白名单非空且命令未命中时的处理，默认 deny */
  onUnmatched: "deny" | "allow";
}

export interface TunnelConfig {
  /** cloudflared 可执行文件路径，默认 Program Files (x86) 下的安装位置 */
  cloudflaredPath?: string;
  /** 隧道配置（ingress）路径，默认 %USERPROFILE%\.cloudflared\config.yml */
  configPath?: string;
  /** 启动服务时自动拉起隧道，默认开启 */
  autoStart?: boolean;
  /** 进程异常退出后自动重启（守护），默认开启 */
  autoRestart?: boolean;
  /** cloudflared 本地 metrics 端口，默认 20241（cloudflared 自己的默认监听端口） */
  metricsPort?: number;
}

export interface UpstreamConfig {
  /** HTTP 上游 MCP 地址（仅允许 https:// 或本机回环 http://） */
  url: string;
  /** 是否启用，默认 true */
  enabled: boolean;
  /** 传输协议：streamable-http（默认）或 sse */
  transport: UpstreamTransport;
  /** 静态请求头（严禁透传下游 OAuth 令牌） */
  headers?: Record<string, string>;
  /** 单次调用超时（毫秒），省略时沿用 config.defaultTimeoutMs */
  timeoutMs?: number;
  /** 工具名前缀；省略时默认 upstreamId，显式 "" 表示免前缀 */
  prefix?: string;
  /** 运行边界提示（trim 后最长 200 字符），聚合暴露时附加到工具描述末尾 */
  descriptionHint?: string;
  /** 按上游原始工具名匹配的大小写敏感 * 通配白名单（省略或空数组不限制） */
  allow?: string[];
  /** 按上游原始工具名匹配的大小写敏感 * 通配黑名单（优先于 allow） */
  deny?: string[];
}

export interface TargetConfig {
  /** 目标唯一标识 */
  id: string;
  /** 节点标识，默认 "local" */
  nodeId: string;
  /** 目标根目录路径 */
  path: string;
  /** 可选展示标签 */
  label?: string;
}

export interface AllowedPathConfig {
  /** 规范化后的本地绝对路径 */
  path: string;
  /** 是否只读（默认 true；为 true 时仅允许 read / glob / grep，禁止 write / edit / bash / job_start） */
  readonly: boolean;
  /** 可选备注名称 */
  label?: string;
}

export interface AppConfig {
  /** 唯一允许访问的根目录，绝对路径 */
  root: string;
  /** stdio 给本机客户端，http 给云端 AI */
  transport: "stdio" | "http";
  port: number;
  /** 本地面板端口，默认 port + 1；面板与 MCP 分开监听，停服务时面板不掉线 */
  panelPort: number;
  /** http 模式的 Bearer token，空串表示不校验（仅限本机调试） */
  token: string;
  shell: ShellKind;
  /** 单个工具返回内容的上限，超出部分截断 */
  maxOutputBytes: number;
  /** 单条命令默认超时 */
  defaultTimeoutMs: number;
  /** 服务日志输出阈值，默认 info */
  logLevel: LogLevel;
  /** 公网入口门禁模式：google（默认，仅放行 Google 官方来源与本机直连）或 any */
  ingressMode: IngressMode;
  /** 命令闸门：白/黑名单与未命中策略，原样透传给执行器 */
  commandPolicy: CommandPolicyConfig;
  /** 隧道公网地址（命名隧道固定地址），配了面板才会去探测连通性 */
  tunnelUrl?: string;
  /** Tailscale Funnel 固定公网地址（与命名隧道 tunnelUrl 独立存储，切换不互相覆盖） */
  tailscaleUrl?: string;
  /** 激活的公网隧道渠道：单通道互斥；省略时有 tunnel 段推导为 named，否则 none */
  tunnelMode?: TunnelMode;
  /** 本机 cloudflared 命名隧道管理；配置了这个段面板才提供命名隧道启停 */
  tunnel?: TunnelConfig;
  /** HTTP 上游 MCP 映射（键为可读 upstreamId） */
  upstreams?: Record<string, UpstreamConfig>;
  /** 上游图片转内存型临时媒体链的容量上限（MiB） */
  upstreamMedia?: UpstreamMediaConfig;
  /** 已配置的多项目目标映射（键为 targetId） */
  targets?: Record<string, TargetConfig>;
  /** 附加外部授权目录白名单（免绑定按绝对路径直接访问，默认只读） */
  allowedPaths?: AllowedPathConfig[];
  /** 为 true 时未绑定目标的会话 fail-closed 报错，不回退到 root（默认 false） */
  requireTargetBinding?: boolean;
  /** 外部公网入口地址（原生适配 SSH 隧道 / 自建反代 / VPS 域名，规范化去掉末尾斜杠） */
  publicUrl?: string;
}

export interface UpstreamMediaConfig {
  /** 单张上游图片内存上限（MiB），范围 1..40，默认 20 */
  maxImageMb: number;
  /** 全部内存型临时媒体链总预算（MiB），范围 1..512 且 >= maxImageMb，默认 128 */
  maxTotalMb: number;
  /** 单次上游工具调用原始文本返回上限（KiB），范围 4..1024，默认 64 */
  maxTextKb?: number;
}

export interface ResolvedUpstreamMediaConfig {
  maxImageMb: number;
  maxTotalMb: number;
  maxTextKb: number;
}

export const DEFAULT_UPSTREAM_MEDIA: Readonly<ResolvedUpstreamMediaConfig> = {
  maxImageMb: 20,
  maxTotalMb: 128,
  maxTextKb: 64,
};

export function resolveUpstreamMedia(cfg?: UpstreamMediaConfig): ResolvedUpstreamMediaConfig {
  return {
    maxImageMb: cfg?.maxImageMb ?? DEFAULT_UPSTREAM_MEDIA.maxImageMb,
    maxTotalMb: cfg?.maxTotalMb ?? DEFAULT_UPSTREAM_MEDIA.maxTotalMb,
    maxTextKb: cfg?.maxTextKb ?? DEFAULT_UPSTREAM_MEDIA.maxTextKb,
  };
}

export function normalizeUpstreamMedia(
  raw: unknown,
  sourceLabel = "config.json 的 upstreamMedia",
): UpstreamMediaConfig | undefined {
  if (raw === undefined) return undefined;
  if (raw === null || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(`${sourceLabel} 必须是 JSON 对象`);
  }
  const obj = raw as Record<string, unknown>;
  const rawImage = obj.maxImageMb;
  const rawTotal = obj.maxTotalMb;
  const rawTextKb = obj.maxTextKb;

  let maxImageMb = DEFAULT_UPSTREAM_MEDIA.maxImageMb;
  if (rawImage !== undefined) {
    if (typeof rawImage !== "number" || !Number.isInteger(rawImage) || rawImage < 1 || rawImage > 40) {
      throw new Error(`${sourceLabel}.maxImageMb 必须是 1..40 之间的整数（MiB）`);
    }
    maxImageMb = rawImage;
  }

  let maxTotalMb = DEFAULT_UPSTREAM_MEDIA.maxTotalMb;
  if (rawTotal !== undefined) {
    if (typeof rawTotal !== "number" || !Number.isInteger(rawTotal) || rawTotal < 1 || rawTotal > 512) {
      throw new Error(`${sourceLabel}.maxTotalMb 必须是 1..512 之间的整数（MiB）`);
    }
    maxTotalMb = rawTotal;
  }

  if (maxTotalMb < maxImageMb) {
    throw new Error(`${sourceLabel}.maxTotalMb (${maxTotalMb}) 不能小于 maxImageMb (${maxImageMb})`);
  }

  let maxTextKb: number | undefined;
  if (rawTextKb !== undefined) {
    if (typeof rawTextKb !== "number" || !Number.isInteger(rawTextKb) || rawTextKb < 4 || rawTextKb > 1024) {
      throw new Error(`${sourceLabel}.maxTextKb 必须是 4..1024 之间的整数（KiB）`);
    }
    maxTextKb = rawTextKb;
  }

  return {
    maxImageMb,
    maxTotalMb,
    ...(maxTextKb !== undefined ? { maxTextKb } : {}),
  };
}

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

/** 命令闸门配置校验：形状不对启动即报错，不带着坏配置起服务 */
export function normalizeCommandPolicy(raw: unknown): CommandPolicyConfig {
  if (raw === undefined || raw === null) {
    return { allow: [], deny: [], onUnmatched: "deny" };
  }
  if (typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("config.json 的 commandPolicy 应是对象（{ allow, deny, onUnmatched }）");
  }
  const { allow, deny, onUnmatched } = raw as Record<string, unknown>;
  const stringList = (value: unknown, field: string): string[] => {
    if (value === undefined) return [];
    if (!Array.isArray(value) || value.some((item) => typeof item !== "string")) {
      throw new Error(`config.json 的 commandPolicy.${field} 必须是字符串数组`);
    }
    return (value as string[]).map((item) => item.trim()).filter((item) => item !== "");
  };
  const unmatched = onUnmatched ?? "deny";
  if (unmatched !== "deny" && unmatched !== "allow") {
    throw new Error(
      `config.json 的 commandPolicy.onUnmatched 只支持 "deny" 或 "allow"，当前值: ${JSON.stringify(onUnmatched)}`,
    );
  }
  return { allow: stringList(allow, "allow"), deny: stringList(deny, "deny"), onUnmatched: unmatched };
}

/** 隧道管理配置校验：形状不对启动即报错 */
function normalizeTunnel(raw: unknown): TunnelConfig | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(
      "config.json 的 tunnel 应是对象（{ cloudflaredPath?, configPath?, autoStart?, autoRestart?, metricsPort? }）",
    );
  }
  const { cloudflaredPath, configPath, autoStart, autoRestart, metricsPort } = raw as Record<string, unknown>;
  for (const [key, value] of [
    ["cloudflaredPath", cloudflaredPath],
    ["configPath", configPath],
  ] as const) {
    if (value !== undefined && (typeof value !== "string" || !value.trim())) {
      throw new Error(`config.json 的 tunnel.${key} 必须是非空字符串`);
    }
  }
  if (autoStart !== undefined && typeof autoStart !== "boolean") {
    throw new Error("config.json 的 tunnel.autoStart 必须是布尔值");
  }
  if (autoRestart !== undefined && typeof autoRestart !== "boolean") {
    throw new Error("config.json 的 tunnel.autoRestart 必须是布尔值");
  }
  if (
    metricsPort !== undefined &&
    (typeof metricsPort !== "number" || !Number.isInteger(metricsPort) || metricsPort < 1 || metricsPort > 65535)
  ) {
    throw new Error("config.json 的 tunnel.metricsPort 必须是 1-65535 的整数");
  }
  const result: TunnelConfig = {};
  if (typeof cloudflaredPath === "string" && cloudflaredPath.trim()) {
    result.cloudflaredPath = cloudflaredPath.trim();
  }
  if (typeof configPath === "string" && configPath.trim()) result.configPath = configPath.trim();
  if (typeof autoStart === "boolean") result.autoStart = autoStart;
  if (typeof autoRestart === "boolean") result.autoRestart = autoRestart;
  if (typeof metricsPort === "number") result.metricsPort = metricsPort;
  return result;
}

function safeHeaderLabel(name: string): string {
  return name.toLowerCase().includes("authorization") ? "auth-header" : name;
}

/** 校验 upstreamId 合法性（1-32 位字母/数字/下划线/连字符） */
export function validateUpstreamId(id: string): void {
  if (!UPSTREAM_ID_RE.test(id)) {
    throw new Error(
      `config.json 的 upstreamId "${id}" 非法：只允许 1-32 位字母、数字、下划线与连字符`,
    );
  }
}

/** 校验上游 URL：仅允许 https:// 或严格匹配的本机回环 http://，拒绝内嵌凭据 */
export function normalizeUpstreamUrl(raw: unknown, id: string): string {
  if (typeof raw !== "string" || !raw.trim()) {
    throw new Error(`config.json 的 upstreams.${id}.url 必须是非空字符串`);
  }
  const trimmed = raw.trim();
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`config.json 的 upstreams.${id}.url 不是合法 URL`);
  }
  if (parsed.username !== "" || parsed.password !== "") {
    throw new Error(`config.json 的 upstreams.${id}.url 禁止内嵌凭据（username/password）`);
  }
  if (parsed.protocol === "https:") {
    return trimmed;
  }
  if (parsed.protocol === "http:" && isLoopbackUrl(parsed)) {
    return trimmed;
  }
  throw new Error(
    `config.json 的 upstreams.${id}.url 仅允许 https:// 或本机回环（127.0.0.1 / localhost / [::1]）的 http:// 协议`,
  );
}

/** 校验上游静态 headers：合法 HTTP token、大小写去重、禁保留头、禁控制字符与配额上限 */
export function normalizeUpstreamHeaders(
  raw: unknown,
  id: string,
): Record<string, string> | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(`config.json 的 upstreams.${id}.headers 必须是键值对象`);
  }
  const entries = Object.entries(raw as Record<string, unknown>);
  if (entries.length === 0) return undefined;
  if (entries.length > MAX_UPSTREAM_HEADERS) {
    throw new Error(`config.json 的 upstreams.${id}.headers 最多允许 ${MAX_UPSTREAM_HEADERS} 个请求头`);
  }

  const seenLower = new Set<string>();
  const normalized: Record<string, string> = {};
  let totalBytes = 0;

  for (const [key, value] of entries) {
    if (!HTTP_HEADER_NAME_RE.test(key)) {
      throw new Error(`config.json 的 upstreams.${id}.headers 包含非法请求头名`);
    }
    const keyBytes = Buffer.byteLength(key, "utf8");
    if (keyBytes > MAX_UPSTREAM_HEADER_NAME_BYTES) {
      throw new Error(
        `config.json 的 upstreams.${id}.headers 请求头名超过 ${MAX_UPSTREAM_HEADER_NAME_BYTES} 字节上限`,
      );
    }
    const lower = key.toLowerCase();
    if (seenLower.has(lower)) {
      throw new Error(
        `config.json 的 upstreams.${id}.headers 存在大小写重复冲突的请求头 (${safeHeaderLabel(key)})`,
      );
    }
    seenLower.add(lower);
    if (RESERVED_UPSTREAM_HEADERS.has(lower)) {
      throw new Error(
        `config.json 的 upstreams.${id}.headers 禁止覆盖协议保留头 (${safeHeaderLabel(key)})`,
      );
    }
    if (typeof value !== "string") {
      throw new Error(
        `config.json 的 upstreams.${id}.headers.${safeHeaderLabel(key)} 必须是字符串`,
      );
    }
    if (!HTTP_HEADER_VALUE_RE.test(value)) {
      throw new Error(
        `config.json 的 upstreams.${id}.headers.${safeHeaderLabel(key)} 包含非法控制字符或换行`,
      );
    }
    const valueBytes = Buffer.byteLength(value, "utf8");
    if (valueBytes > MAX_UPSTREAM_HEADER_VALUE_BYTES) {
      throw new Error(
        `config.json 的 upstreams.${id}.headers.${safeHeaderLabel(key)} 超过 ${MAX_UPSTREAM_HEADER_VALUE_BYTES} 字节上限`,
      );
    }
    totalBytes += keyBytes + valueBytes;
    if (totalBytes > MAX_UPSTREAM_HEADERS_TOTAL_BYTES) {
      throw new Error(
        `config.json 的 upstreams.${id}.headers 总体积超过 ${MAX_UPSTREAM_HEADERS_TOTAL_BYTES} 字节上限`,
      );
    }
    normalized[key] = value;
  }

  return normalized;
}

/** 校验单条上游 MCP 配置（loadConfig 与面板 CRUD 同源复用） */
export function normalizeUpstreamConfig(id: string, raw: unknown): UpstreamConfig {
  validateUpstreamId(id);
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(`config.json 的 upstreams.${id} 必须是对象`);
  }
  const obj = raw as Record<string, unknown>;
  const url = normalizeUpstreamUrl(obj.url, id);

  let enabled = true;
  if (obj.enabled !== undefined) {
    if (typeof obj.enabled !== "boolean") {
      throw new Error(`config.json 的 upstreams.${id}.enabled 必须是布尔值`);
    }
    enabled = obj.enabled;
  }

  let transport: UpstreamTransport = "streamable-http";
  if (obj.transport !== undefined) {
    if (typeof obj.transport !== "string" || !VALID_UPSTREAM_TRANSPORTS.has(obj.transport)) {
      throw new Error(
        `config.json 的 upstreams.${id}.transport 只支持 "streamable-http" 或 "sse"，收到 ${JSON.stringify(obj.transport)}`,
      );
    }
    transport = obj.transport as UpstreamTransport;
  }

  const headers = normalizeUpstreamHeaders(obj.headers, id);

  let timeoutMs: number | undefined;
  if (obj.timeoutMs !== undefined && obj.timeoutMs !== null) {
    timeoutMs = normalizePositiveInt(obj.timeoutMs, `upstreams.${id}.timeoutMs`);
  }

  let prefix: string | undefined;
  if (obj.prefix !== undefined && obj.prefix !== null) {
    if (typeof obj.prefix !== "string") {
      throw new Error(`config.json 的 upstreams.${id}.prefix 必须是字符串`);
    }
    if (obj.prefix === "") {
      prefix = "";
    } else {
      if (obj.prefix.length > MAX_UPSTREAM_PREFIX_CHARS) {
        throw new Error(
          `config.json 的 upstreams.${id}.prefix 长度不能超过 ${MAX_UPSTREAM_PREFIX_CHARS} 字符`,
        );
      }
      const stripped = obj.prefix.replace(/[^a-zA-Z0-9_-]/g, "");
      if (stripped.length === 0) {
        throw new Error(
          `config.json 的 upstreams.${id}.prefix 清洗非 [a-zA-Z0-9_-] 字符后为空，请提供有效前缀或显式设为 ""`,
        );
      }
      prefix = obj.prefix.replace(/[^a-zA-Z0-9_-]/g, "_");
    }
  }

  const normalizePatternList = (value: unknown, field: "allow" | "deny"): string[] | undefined => {
    if (value === undefined || value === null) return undefined;
    if (!Array.isArray(value) || value.some((item) => typeof item !== "string")) {
      throw new Error(`config.json 的 upstreams.${id}.${field} 必须是字符串数组`);
    }
    const cleaned = (value as string[]).map((item) => item.trim()).filter((item) => item !== "");
    return cleaned.length > 0 ? cleaned : undefined;
  };

  const allow = normalizePatternList(obj.allow, "allow");
  const deny = normalizePatternList(obj.deny, "deny");

  let descriptionHint: string | undefined;
  if (obj.descriptionHint !== undefined && obj.descriptionHint !== null) {
    if (typeof obj.descriptionHint !== "string") {
      throw new Error(`config.json 的 upstreams.${id}.descriptionHint 必须是字符串`);
    }
    const trimmedHint = obj.descriptionHint.trim();
    if (trimmedHint.length > MAX_UPSTREAM_DESCRIPTION_HINT_CHARS) {
      throw new Error(
        `config.json 的 upstreams.${id}.descriptionHint 长度不能超过 ${MAX_UPSTREAM_DESCRIPTION_HINT_CHARS} 字符`,
      );
    }
    if (trimmedHint.length > 0) {
      descriptionHint = trimmedHint;
    }
  }

  return {
    url,
    enabled,
    transport,
    ...(headers ? { headers } : {}),
    ...(timeoutMs !== undefined ? { timeoutMs } : {}),
    ...(prefix !== undefined ? { prefix } : {}),
    ...(descriptionHint !== undefined ? { descriptionHint } : {}),
    ...(allow ? { allow } : {}),
    ...(deny ? { deny } : {}),
  };
}

/** 校验 upstreams 整段配置 */
export function normalizeUpstreams(raw: unknown): Record<string, UpstreamConfig> | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("config.json 的 upstreams 必须是对象映射（{ [upstreamId]: UpstreamConfig }）");
  }
  const entries = Object.entries(raw as Record<string, unknown>);
  if (entries.length === 0) return undefined;
  const result: Record<string, UpstreamConfig> = {};
  for (const [id, item] of entries) {
    result[id] = normalizeUpstreamConfig(id, item);
  }
  return result;
}

/** 校验 targetId 合法性（字母或数字开头，长度 1-64，仅允许字母/数字/点/下划线/连字符） */
export function validateTargetId(id: string): void {
  if (typeof id !== "string" || !TARGET_ID_RE.test(id)) {
    throw new Error(
      `config.json 的 targetId "${String(id)}" 非法：必须以字母或数字开头，长度 1-64，仅允许字母、数字、点、下划线与连字符`,
    );
  }
}

/** 校验单条多项目目标配置（loadConfig 与 TargetsFacade 同源复用） */
export function normalizeTargetConfig(id: string, raw: unknown): TargetConfig {
  validateTargetId(id);
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(`config.json 的 targets.${id} 必须是对象`);
  }
  const obj = raw as Record<string, unknown>;
  if (obj.id !== undefined) {
    if (typeof obj.id !== "string" || obj.id.trim() !== id) {
      throw new Error(`config.json 的 targets.${id}.id 必须与键名 "${id}" 一致`);
    }
  }

  let nodeId = "local";
  if (obj.nodeId !== undefined && obj.nodeId !== null) {
    if (typeof obj.nodeId !== "string" || !obj.nodeId.trim()) {
      throw new Error(`config.json 的 targets.${id}.nodeId 必须是非空字符串`);
    }
    const trimmedNodeId = obj.nodeId.trim();
    if (/\s/.test(trimmedNodeId)) {
      throw new Error(`config.json 的 targets.${id}.nodeId 不能包含空白字符`);
    }
    nodeId = trimmedNodeId;
  }

  if (typeof obj.path !== "string" || !obj.path.trim()) {
    throw new Error(`config.json 的 targets.${id}.path 必须是非空字符串`);
  }
  const trimmedPath = obj.path.trim();
  const normalizedPath = nodeId === "local" ? path.resolve(trimmedPath) : trimmedPath;

  let label: string | undefined;
  if (obj.label !== undefined && obj.label !== null) {
    if (typeof obj.label !== "string") {
      throw new Error(`config.json 的 targets.${id}.label 必须是字符串`);
    }
    const trimmedLabel = obj.label.trim();
    if (trimmedLabel.length > MAX_TARGET_LABEL_CHARS) {
      throw new Error(`config.json 的 targets.${id}.label 长度不能超过 ${MAX_TARGET_LABEL_CHARS} 字符`);
    }
    if (trimmedLabel.length > 0) {
      label = trimmedLabel;
    }
  }

  return {
    id,
    nodeId,
    path: normalizedPath,
    ...(label !== undefined ? { label } : {}),
  };
}

/** 校验 targets 整段配置 */
export function normalizeTargets(raw: unknown): Record<string, TargetConfig> | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("config.json 的 targets 必须是对象映射（{ [targetId]: TargetConfig }）");
  }
  const entries = Object.entries(raw as Record<string, unknown>);
  if (entries.length === 0) return undefined;
  const result: Record<string, TargetConfig> = {};
  for (const [id, item] of entries) {
    result[id] = normalizeTargetConfig(id, item);
  }
  return result;
}

/** 外部公网入口地址校验：规范化去掉末尾斜杠并校验 http:// 或 https:// */
export function normalizePublicUrl(
  value: unknown,
  sourceLabel = "config.json 的 publicUrl",
): string | undefined {
  if (value === undefined || value === null) return undefined;
  if (typeof value !== "string") {
    throw new Error(`${sourceLabel} 必须是字符串`);
  }
  const trimmed = value.trim();
  if (!trimmed) return undefined;
  if (/\s/.test(trimmed)) {
    throw new Error(`${sourceLabel} 不能包含空白字符`);
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`${sourceLabel} 不是合法 URL`);
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Error(`${sourceLabel} 仅支持 http:// 或 https:// 协议`);
  }
  if (parsed.username !== "" || parsed.password !== "") {
    throw new Error(`${sourceLabel} 禁止内嵌凭据（username/password）`);
  }
  return trimmed.replace(/\/+$/, "");
}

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

/** 正整数配置字段校验（loadConfig 与面板快捷设置同源复用） */
export function normalizePositiveInt(value: unknown, field: string): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value <= 0) {
    throw new Error(`config.json 的 ${field} 必须是正整数`);
  }
  return value;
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

/** 规范化附加外部授权目录列表；空数组或未提供返回 undefined */
export function normalizeAllowedPaths(raw: unknown): AllowedPathConfig[] | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (!Array.isArray(raw)) {
    throw new Error("config.json 的 allowedPaths 必须是数组");
  }
  const result: AllowedPathConfig[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (!item || typeof item !== "object") {
      throw new Error("config.json 的 allowedPaths 每项必须是对象");
    }
    const obj = item as Record<string, unknown>;
    const rawPath = typeof obj.path === "string" ? obj.path.trim() : "";
    if (!rawPath) {
      throw new Error("config.json 的 allowedPaths 每项必须包含非空 path");
    }
    const resolved = path.resolve(rawPath);
    const key = process.platform === "win32" ? resolved.toLowerCase() : resolved;
    if (seen.has(key)) continue;
    seen.add(key);
    const readonly = obj.readonly === undefined ? true : Boolean(obj.readonly);
    const label = typeof obj.label === "string" && obj.label.trim() ? obj.label.trim() : undefined;
    result.push({
      path: resolved,
      readonly,
      ...(label ? { label } : {}),
    });
  }
  return result.length > 0 ? result : undefined;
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
