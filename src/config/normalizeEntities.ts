import path from "node:path";
import { isLoopbackUrl } from "../proxy.js";
import {
  DEFAULT_UPSTREAM_MEDIA,
  type AllowedPathConfig,
  type CommandPolicyConfig,
  type IngressMode,
  type LogLevel,
  type TargetConfig,
  type TunnelConfig,
  type TunnelMode,
  type UpstreamConfig,
  type UpstreamMediaConfig,
  type UpstreamTransport,
} from "./types.js";

export { VALID_INGRESS_MODES, VALID_LOG_LEVELS, VALID_TUNNEL_MODES };

/** 正整数配置字段校验（loadConfig 与面板快捷设置同源复用） */
export function normalizePositiveInt(value: unknown, field: string): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value <= 0) {
    throw new Error(`config.json 的 ${field} 必须是正整数`);
  }
  return value;
}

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
export function normalizeTunnel(raw: unknown): TunnelConfig | undefined {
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
