import { createHash } from "node:crypto";
import type { Client } from "@modelcontextprotocol/sdk/client/index.js";
import type { SSEClientTransport } from "@modelcontextprotocol/sdk/client/sse.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import type { Tool } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import type { CircuitBreaker, UpstreamHealthState } from "../circuitBreaker.js";
import type { UpstreamConfig } from "../config.js";
import { redactText, sanitizeErrorText } from "../log.js";
import { TOOL_SUMMARY } from "../tools.js";

export const MAX_TOOLS_PER_UPSTREAM = 500;
export const MAX_EXPOSED_TOOL_NAME_CHARS = 48;
export const DEFAULT_LIST_TIMEOUT_MS = 4_000;
export const CLOSE_TIMEOUT_MS = 3_000;
export const STREAMABLE_MAX_RETRIES = 10;

/** 宽松透传上游 tools/call 结果，避免畸形 Base64 在 SDK 校验层直接整次报错而跳过优雅降级 */
export const UPSTREAM_CALL_TOOL_RESULT_SCHEMA = z
  .object({
    content: z.array(z.any()).optional(),
    isError: z.boolean().optional(),
    structuredContent: z.unknown().optional(),
  })
  .passthrough();

export const BUILTIN_TOOL_NAMES: ReadonlySet<string> = new Set(TOOL_SUMMARY.map((t) => t.name));

export interface UpstreamStatusSnapshot {
  id: string;
  enabled: boolean;
  health: UpstreamHealthState;
  lastSyncedAt: number | null;
  toolCount: number;
  lastError: string | null;
}

export interface AggregatedToolSummary {
  name: string;
  upstreamId: string;
  originalName: string;
  description?: string;
}

export interface ReconcileResult {
  changed: boolean;
  toolsChanged: boolean;
  generation: number;
}

export interface UpstreamManagerOptions {
  /** 上游目录变化或刷新后通知下游活跃会话扇出 list_changed */
  onToolsChanged?: () => void;
  /** 可注入时钟 */
  now?: () => number;
  /** 覆盖单上游 tools/list 短超时（毫秒，默认 4000） */
  listTimeoutMs?: number;
}

export interface ToolRoute {
  upstreamId: string;
  originalName: string;
  tool: Tool;
}

export interface ConnectedHandle {
  client: Client;
  transport: StreamableHTTPClientTransport | SSEClientTransport;
}

export interface UpstreamEntry {
  id: string;
  config: UpstreamConfig;
  breaker: CircuitBreaker;
  client: Client | null;
  transport: StreamableHTTPClientTransport | SSEClientTransport | null;
  connectPromise: Promise<ConnectedHandle> | null;
  connectAbort: AbortController | null;
  resetState: {
    transport: StreamableHTTPClientTransport | SSEClientTransport;
    promise: Promise<void>;
  } | null;
  refreshPromise: Promise<boolean> | null;
  refreshSeq: number;
  rawTools: Tool[];
  lastSyncedAt: number | null;
  lastError: string | null;
  retired: boolean;
}

/** 大小写敏感的 * 通配匹配 */
export function matchesWildcard(pattern: string, value: string): boolean {
  const escaped = pattern.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*");
  return new RegExp(`^${escaped}$`).test(value);
}

/** 按上游原始工具名判定是否允许暴露/调用：deny 优先于 allow，allow 省略或空数组不限制 */
export function isUpstreamToolAllowed(originalName: string, upstream: UpstreamConfig): boolean {
  if (upstream.deny && upstream.deny.some((p) => matchesWildcard(p, originalName))) {
    return false;
  }
  if (upstream.allow && upstream.allow.length > 0) {
    return upstream.allow.some((p) => matchesWildcard(p, originalName));
  }
  return true;
}

/** 计算上游工具的暴露名：拼接前缀、清洗非 [a-zA-Z0-9_-] 为 _、超 48 字符截断并拼 6 位确定性 SHA-256 hex 短哈希 */
export function computeExposedToolName(
  upstreamId: string,
  upstream: Pick<UpstreamConfig, "prefix">,
  originalName: string,
): string {
  const effectivePrefix = upstream.prefix === undefined ? upstreamId : upstream.prefix;
  const combined = effectivePrefix !== "" ? `${effectivePrefix}__${originalName}` : originalName;
  const sanitized = combined.replace(/[^a-zA-Z0-9_-]/g, "_");
  if (sanitized.length <= MAX_EXPOSED_TOOL_NAME_CHARS) {
    return sanitized;
  }
  const hash = createHash("sha256")
    .update(`${upstreamId}:${originalName}`)
    .digest("hex")
    .slice(0, 6);
  return `${sanitized.slice(0, MAX_EXPOSED_TOOL_NAME_CHARS - 7)}_${hash}`;
}

export function normalizeInputSchema(raw: unknown): Tool["inputSchema"] | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return null;
  }
  const obj = raw as Record<string, unknown>;
  if (obj.type === undefined) {
    return { type: "object", ...obj } as Tool["inputSchema"];
  }
  if (obj.type !== "object") {
    return null;
  }
  return { ...obj } as Tool["inputSchema"];
}

export function extractErrorMessage(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err);
  return sanitizeErrorText(redactText(raw));
}

/** 识别上游 MCP 协议参数错误（JSON-RPC -32602 InvalidParams），不误判为瞬时故障或熔断 */
export function isUpstreamInvalidParamsError(err: unknown): boolean {
  if (typeof err === "object" && err !== null) {
    const code = (err as { code?: unknown }).code;
    if (code === -32602) return true;
  }
  const raw = err instanceof Error ? err.message : String(err);
  return /\b-32602\b/.test(raw);
}

/** 识别不可通过重试解决的上游不可用错误（如鉴权拒绝 401/403、上游已停止） */
export function isNonRetryableUpstreamError(err: unknown, sanitizedMsg: string): boolean {
  if (typeof err === "object" && err !== null) {
    const code = (err as { code?: unknown }).code;
    if (code === 401 || code === 403) return true;
  }
  return /\b(401|403)\b/.test(sanitizedMsg) || /已停止|已禁用/.test(sanitizedMsg);
}

export function isSessionExpired404(err: unknown): boolean {
  if (typeof err === "object" && err !== null) {
    const code = (err as { code?: unknown }).code;
    if (code === 404) return true;
  }
  const msg = err instanceof Error ? err.message : String(err);
  return /\b404\b/.test(msg) || /session not found/i.test(msg);
}

export async function withTimeout<T>(promise: Promise<T>, timeoutMs: number, label: string): Promise<T> {
  let timer: NodeJS.Timeout | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => {
          reject(new Error(`${label} 超时 (${timeoutMs}ms)`));
        }, timeoutMs);
        timer.unref();
      }),
    ]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

export async function closeClientWithTimeout(
  client: Client | null,
  transport: StreamableHTTPClientTransport | SSEClientTransport | null,
  timeoutMs = CLOSE_TIMEOUT_MS,
): Promise<void> {
  const work = async () => {
    if (transport instanceof StreamableHTTPClientTransport && transport.sessionId) {
      await transport.terminateSession().catch(() => undefined);
    }
    if (client) {
      await client.close().catch(() => undefined);
    } else if (transport) {
      await transport.close().catch(() => undefined);
    }
  };
  await withTimeout(work(), timeoutMs, "关闭上游客户端").catch(() => undefined);
}

export function headersEqual(a?: Record<string, string>, b?: Record<string, string>): boolean {
  const keysA = a ? Object.keys(a) : [];
  const keysB = b ? Object.keys(b) : [];
  if (keysA.length !== keysB.length) return false;
  for (const key of keysA) {
    if (!b || !Object.prototype.hasOwnProperty.call(b, key) || a![key] !== b[key]) {
      return false;
    }
  }
  return true;
}

export function stringArrayEqual(a?: string[], b?: string[]): boolean {
  const listA = a ?? [];
  const listB = b ?? [];
  if (listA.length !== listB.length) return false;
  for (let i = 0; i < listA.length; i += 1) {
    if (listA[i] !== listB[i]) return false;
  }
  return true;
}

export function needsClientRebuild(prev: UpstreamConfig, next: UpstreamConfig): boolean {
  return (
    prev.url !== next.url ||
    prev.transport !== next.transport ||
    prev.enabled !== next.enabled ||
    !headersEqual(prev.headers, next.headers)
  );
}

export function needsRouteRebuild(prev: UpstreamConfig, next: UpstreamConfig): boolean {
  return (
    prev.prefix !== next.prefix ||
    prev.descriptionHint !== next.descriptionHint ||
    !stringArrayEqual(prev.allow, next.allow) ||
    !stringArrayEqual(prev.deny, next.deny)
  );
}

/** 聚合暴露上游工具描述：末尾附加来源与可选运行边界提示 */
export function formatAggregatedToolDescription(
  upstreamId: string,
  rawDescription: string | undefined,
  descriptionHint?: string,
): string {
  const base = typeof rawDescription === "string" ? rawDescription.trim() : "";
  const hint = typeof descriptionHint === "string" ? descriptionHint.trim() : "";
  if (hint) {
    return base ? `${base}（上游: ${upstreamId}｜${hint}）` : `[上游: ${upstreamId}] ${hint}`;
  }
  return base ? `${base}（上游: ${upstreamId}）` : `[上游: ${upstreamId}]`;
}
