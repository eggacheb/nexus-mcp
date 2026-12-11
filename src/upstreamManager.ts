import { createHash } from "node:crypto";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { SSEClientTransport } from "@modelcontextprotocol/sdk/client/sse.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { ToolListChangedNotificationSchema } from "@modelcontextprotocol/sdk/types.js";
import type { CallToolResult, Tool } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import { CircuitBreaker } from "./circuitBreaker.js";
import type { UpstreamHealthState } from "./circuitBreaker.js";
import type { AppConfig, UpstreamConfig } from "./config.js";
import { logDebug, logInfo, logWarn, redactText, sanitizeErrorText, sanitizeUrlForLog } from "./log.js";
import { createDirectFetch, createNoRedirectFetch, isLoopbackUrl } from "./proxy.js";
import { TOOL_SUMMARY } from "./tools.js";
import { VERSION } from "./version.js";

const MAX_TOOLS_PER_UPSTREAM = 500;
const MAX_EXPOSED_TOOL_NAME_CHARS = 48;
const DEFAULT_LIST_TIMEOUT_MS = 4_000;
const CLOSE_TIMEOUT_MS = 3_000;
const STREAMABLE_MAX_RETRIES = 10;

/** 宽松透传上游 tools/call 结果，避免畸形 Base64 在 SDK 校验层直接整次报错而跳过优雅降级 */
const UPSTREAM_CALL_TOOL_RESULT_SCHEMA = z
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

interface ToolRoute {
  upstreamId: string;
  originalName: string;
  tool: Tool;
}

interface ConnectedHandle {
  client: Client;
  transport: StreamableHTTPClientTransport | SSEClientTransport;
}

interface UpstreamEntry {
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

function normalizeInputSchema(raw: unknown): Tool["inputSchema"] | null {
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

function extractErrorMessage(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err);
  return sanitizeErrorText(redactText(raw));
}

/** 识别上游 MCP 协议参数错误（JSON-RPC -32602 InvalidParams），不误判为瞬时故障或熔断 */
function isUpstreamInvalidParamsError(err: unknown): boolean {
  if (typeof err === "object" && err !== null) {
    const code = (err as { code?: unknown }).code;
    if (code === -32602) return true;
  }
  const raw = err instanceof Error ? err.message : String(err);
  return /\b-32602\b/.test(raw);
}

/** 识别不可通过重试解决的上游不可用错误（如鉴权拒绝 401/403、上游已停止） */
function isNonRetryableUpstreamError(err: unknown, sanitizedMsg: string): boolean {
  if (typeof err === "object" && err !== null) {
    const code = (err as { code?: unknown }).code;
    if (code === 401 || code === 403) return true;
  }
  return /\b(401|403)\b/.test(sanitizedMsg) || /已停止|已禁用/.test(sanitizedMsg);
}

function isSessionExpired404(err: unknown): boolean {
  if (typeof err === "object" && err !== null) {
    const code = (err as { code?: unknown }).code;
    if (code === 404) return true;
  }
  const msg = err instanceof Error ? err.message : String(err);
  return /\b404\b/.test(msg) || /session not found/i.test(msg);
}

async function withTimeout<T>(promise: Promise<T>, timeoutMs: number, label: string): Promise<T> {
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

async function closeClientWithTimeout(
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

function headersEqual(a?: Record<string, string>, b?: Record<string, string>): boolean {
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

function stringArrayEqual(a?: string[], b?: string[]): boolean {
  const listA = a ?? [];
  const listB = b ?? [];
  if (listA.length !== listB.length) return false;
  for (let i = 0; i < listA.length; i += 1) {
    if (listA[i] !== listB[i]) return false;
  }
  return true;
}

function needsClientRebuild(prev: UpstreamConfig, next: UpstreamConfig): boolean {
  return (
    prev.url !== next.url ||
    prev.transport !== next.transport ||
    prev.enabled !== next.enabled ||
    !headersEqual(prev.headers, next.headers)
  );
}

function needsRouteRebuild(prev: UpstreamConfig, next: UpstreamConfig): boolean {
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

/**
 * 协议层 HTTP 上游 MCP 管理器：
 * 维护跨会话共享单客户端、三态熔断、命名空间与双向路由、部分成功聚合与生命周期原语。
 */
export class UpstreamManager {
  private config: AppConfig;
  private readonly onToolsChanged?: () => void;
  private readonly now: () => number;
  private readonly listTimeoutMs: number;

  private entries = new Map<string, UpstreamEntry>();
  private routes = new Map<string, ToolRoute>();
  private stopped = false;
  private generation = 0;

  constructor(config: AppConfig, options: UpstreamManagerOptions = {}) {
    this.config = config;
    this.onToolsChanged = options.onToolsChanged;
    this.now = options.now ?? Date.now;
    this.listTimeoutMs = options.listTimeoutMs ?? DEFAULT_LIST_TIMEOUT_MS;
    this.initEntriesFromConfig(config);
  }

  /** 当前单调递增的配置/生命周期版本号，用于丢弃过期异步回调 */
  getGeneration(): number {
    return this.generation;
  }

  /** 无锁幂等启动/重启复位原语：递增 generation、退役并异步关闭旧条目、清除停服标记、重置熔断态与工具缓存，以最新配置允许惰性建连 */
  start(latestConfig: AppConfig): void {
    this.generation += 1;
    const oldEntries = [...this.entries.values()];
    if (oldEntries.length > 0) {
      void this.retireEntries(oldEntries);
    }
    this.config = latestConfig;
    this.stopped = false;
    this.routes.clear();
    this.initEntriesFromConfig(latestConfig);
  }

  /** 无锁幂等停服原语：递增 generation、标记停服、中止未决建连、并发带 3s 超时关闭全部上游客户端并清空缓存 */
  async stop(): Promise<void> {
    this.generation += 1;
    this.stopped = true;
    const oldEntries = [...this.entries.values()];
    this.entries.clear();
    this.routes.clear();
    await this.retireEntries(oldEntries);
  }

  /**
   * 增量 Diff 配置热加载（由控制面互斥锁串行调用）：
   * - url / transport / headers / enabled 变更：原子切换并退役旧客户端（3s 宽限关闭），新建条目并按短超时同步
   * - prefix / allow / deny 变更：原地保留客户端与工具缓存，重建路由表并通知下游 list_changed
   * - 仅 timeoutMs 变更：原地更新配置，不断连也不推 list_changed
   * - 停服态下仅同步配置快照，不建连也不推 list_changed
   */
  async reconcile(nextConfig: AppConfig, options: { stopped?: boolean } = {}): Promise<ReconcileResult> {
    this.generation += 1;
    const gen = this.generation;
    this.config = nextConfig;

    if (options.stopped ?? this.stopped) {
      this.initEntriesFromConfig(nextConfig);
      this.routes.clear();
      return { changed: false, toolsChanged: false, generation: gen };
    }

    const nextUpstreams = nextConfig.upstreams ?? {};
    const nextEntries = new Map<string, UpstreamEntry>();
    const toRetire: UpstreamEntry[] = [];
    const toSync: UpstreamEntry[] = [];
    let changed = false;
    let toolsChanged = false;

    for (const [id, oldEntry] of this.entries.entries()) {
      if (!Object.prototype.hasOwnProperty.call(nextUpstreams, id)) {
        oldEntry.retired = true;
        oldEntry.connectAbort?.abort();
        oldEntry.connectAbort = null;
        toRetire.push(oldEntry);
        changed = true;
        if (oldEntry.config.enabled) {
          toolsChanged = true;
        }
      }
    }

    for (const [id, nextCfg] of Object.entries(nextUpstreams)) {
      const oldEntry = this.entries.get(id);
      if (!oldEntry) {
        const fresh = this.createEntry(id, nextCfg);
        nextEntries.set(id, fresh);
        changed = true;
        if (nextCfg.enabled) {
          toSync.push(fresh);
          toolsChanged = true;
        }
        continue;
      }

      if (needsClientRebuild(oldEntry.config, nextCfg)) {
        oldEntry.retired = true;
        oldEntry.connectAbort?.abort();
        oldEntry.connectAbort = null;
        toRetire.push(oldEntry);

        const fresh = this.createEntry(id, nextCfg);
        nextEntries.set(id, fresh);
        changed = true;
        if (oldEntry.config.enabled || nextCfg.enabled) {
          toolsChanged = true;
        }
        if (nextCfg.enabled) {
          toSync.push(fresh);
        }
        continue;
      }

      if (needsRouteRebuild(oldEntry.config, nextCfg)) {
        oldEntry.config = nextCfg;
        nextEntries.set(id, oldEntry);
        changed = true;
        if (oldEntry.config.enabled) {
          toolsChanged = true;
        }
        continue;
      }

      if (oldEntry.config.timeoutMs !== nextCfg.timeoutMs) {
        oldEntry.config = nextCfg;
        nextEntries.set(id, oldEntry);
        changed = true;
        continue;
      }

      // 配置完全未变：保持原客户端、熔断态与缓存不动
      oldEntry.config = nextCfg;
      nextEntries.set(id, oldEntry);
    }

    // 先原子替换条目表与路由表，再异步带 3s 超时宽限关闭旧客户端
    this.entries = nextEntries;
    if (toolsChanged) {
      this.rebuildRoutes();
    }
    if (toRetire.length > 0) {
      void this.retireEntries(toRetire);
    }

    if (toSync.length > 0) {
      let reconcileSettled = false;
      const syncTasks = toSync.map((entry) =>
        this.refreshEntry(entry, {
          timeoutMs: entry.config.timeoutMs ?? this.config.defaultTimeoutMs,
        }).then((ok) => {
          if (ok && reconcileSettled && !entry.retired && !this.stopped) {
            this.rebuildRoutes();
            this.onToolsChanged?.();
          }
        }),
      );

      let waitTimer: NodeJS.Timeout | undefined;
      try {
        await Promise.race([
          Promise.allSettled(syncTasks),
          new Promise<void>((resolve) => {
            waitTimer = setTimeout(resolve, this.listTimeoutMs);
            waitTimer.unref();
          }),
        ]);
      } finally {
        if (waitTimer) clearTimeout(waitTimer);
        reconcileSettled = true;
      }

      if (!this.stopped && gen === this.generation) {
        this.rebuildRoutes();
      }
    }

    if (toolsChanged && !this.stopped && gen === this.generation) {
      this.onToolsChanged?.();
    }

    return { changed, toolsChanged, generation: gen };
  }

  /** 手动刷新单个已启用的上游工具目录（跳过熔断 open 拦截，完成后重建路由并通知下游） */
  async refreshUpstream(id: string): Promise<UpstreamStatusSnapshot> {
    if (this.stopped) {
      throw new Error("MCP 服务已停止，无法刷新上游工具目录");
    }
    const entry = this.entries.get(id);
    if (!entry) {
      throw new Error(`未找到上游 MCP: ${id}`);
    }
    if (!entry.config.enabled) {
      throw new Error(`上游 MCP "${id}" 已禁用，无法刷新工具目录`);
    }
    entry.refreshSeq += 1;
    entry.breaker.reset();
    await this.refreshEntry(entry, { force: true });
    if (!this.stopped && !entry.retired) {
      this.rebuildRoutes();
      this.onToolsChanged?.();
    }
    const snapshot = this.getStatuses().find((s) => s.id === id);
    if (!snapshot) {
      throw new Error(`上游 MCP "${id}" 在刷新期间已被移除`);
    }
    return snapshot;
  }

  /** 返回当前已聚合暴露的上游工具摘要（供面板展示） */
  getAggregatedTools(): AggregatedToolSummary[] {
    return [...this.routes.values()].map((route) => ({
      name: route.tool.name,
      upstreamId: route.upstreamId,
      originalName: route.originalName,
      ...(route.tool.description ? { description: route.tool.description } : {}),
    }));
  }

  private async retireEntries(entries: UpstreamEntry[]): Promise<void> {
    for (const entry of entries) {
      entry.retired = true;
      entry.connectAbort?.abort();
      entry.connectAbort = null;
    }
    await Promise.allSettled(
      entries.map((entry) => closeClientWithTimeout(entry.client, entry.transport, CLOSE_TIMEOUT_MS)),
    );
  }

  /** 对外暴露每个上游的健康态、同步时间、已暴露工具数与最近错误摘要 */
  getStatuses(): UpstreamStatusSnapshot[] {
    const counts = new Map<string, number>();
    for (const route of this.routes.values()) {
      counts.set(route.upstreamId, (counts.get(route.upstreamId) ?? 0) + 1);
    }
    const snapshots: UpstreamStatusSnapshot[] = [];
    for (const entry of this.entries.values()) {
      const enabled = entry.config.enabled;
      const connected = entry.client !== null && entry.lastSyncedAt !== null;
      const health: UpstreamHealthState =
        this.stopped || !enabled ? "disconnected" : entry.breaker.healthState(connected);
      snapshots.push({
        id: entry.id,
        enabled,
        health,
        lastSyncedAt: entry.lastSyncedAt,
        toolCount: this.stopped || !enabled ? 0 : (counts.get(entry.id) ?? 0),
        lastError: entry.lastError,
      });
    }
    return snapshots;
  }

  /** 返回当前已聚合的暴露工具清单（按配置顺序与过滤结果） */
  getCachedTools(): Tool[] {
    return [...this.routes.values()].map((r) => r.tool);
  }

  /** 并发拉取所有启用上游的工具目录（部分成功语义：单上游故障/超时/熔断绝不阻断其余上游） */
  async listTools(): Promise<Tool[]> {
    if (this.stopped) return [];
    const enabledEntries = [...this.entries.values()].filter((e) => e.config.enabled);
    if (enabledEntries.length === 0) return [];

    await Promise.allSettled(enabledEntries.map((entry) => this.refreshEntry(entry)));
    if (!this.stopped) {
      this.rebuildRoutes();
    }
    return this.getCachedTools();
  }

  /** 调用暴露的上游工具：冷启动未命中时优先按前缀定向刷新，双向拦截禁用的上游与 allow/deny */
  /** 按暴露工具名查询所属上游与原始工具名（只读，供日志与审计使用） */
  getRouteInfo(exposedName: string): { upstreamId: string; originalName: string } | undefined {
    const route = this.routes.get(exposedName);
    if (!route) return undefined;
    return { upstreamId: route.upstreamId, originalName: route.originalName };
  }

  async callTool(
    exposedName: string,
    args: Record<string, unknown> | undefined,
    extra: { signal?: AbortSignal } = {},
  ): Promise<CallToolResult> {
    if (this.stopped) {
      return {
        content: [
          {
            type: "text",
            text: `[上游不可用｜请勿重复重试] 服务已停止，无法调用上游工具 "${exposedName}"；请直接告知用户检查服务状态或在面板重启。`,
          },
        ],
        isError: true,
      };
    }

    let route = this.routes.get(exposedName);
    if (!route) {
      await this.refreshForColdStart(exposedName);
      route = this.routes.get(exposedName);
    }

    if (!route) {
      return {
        content: [
          {
            type: "text",
            text: `[上游不可用｜请勿重复重试] 未找到工具 "${exposedName}"（上游可能未启用、已过滤或暂不可用）；请直接告知用户检查上游 MCP 服务或在面板刷新。`,
          },
        ],
        isError: true,
      };
    }

    const entry = this.entries.get(route.upstreamId);
    if (!entry || entry.retired || !entry.config.enabled) {
      return {
        content: [
          {
            type: "text",
            text: `[上游不可用｜请勿重复重试] 上游 MCP "${route.upstreamId}" 已禁用或不存在；请直接告知用户检查上游 MCP 服务或在面板刷新。`,
          },
        ],
        isError: true,
      };
    }

    // 双向拦截：调用入口再次校验 allow/deny
    if (!isUpstreamToolAllowed(route.originalName, entry.config)) {
      return {
        content: [
          {
            type: "text",
            text: `[上游不可用｜请勿重复重试] 工具 "${exposedName}" 已被上游 "${entry.id}" 的过滤规则禁止；请直接告知用户检查上游过滤配置。`,
          },
        ],
        isError: true,
      };
    }

    const gate = entry.breaker.canExecute();
    if (!gate.allowed) {
      return {
        content: [
          {
            type: "text",
            text: `[上游不可用｜请勿重复重试] 上游 MCP "${entry.id}" 当前处于熔断状态，请直接告知用户检查上游 MCP 服务或在面板刷新。`,
          },
        ],
        isError: true,
      };
    }

    const timeoutMs = entry.config.timeoutMs ?? this.config.defaultTimeoutMs;
    try {
      const result = await this.withSessionRetry(entry, timeoutMs, extra.signal, async ({ client }) => {
        const rawResult = await client.callTool(
          { name: route.originalName, arguments: args ?? {} },
          UPSTREAM_CALL_TOOL_RESULT_SCHEMA as never,
          {
            signal: extra.signal,
            timeout: timeoutMs,
          },
        );
        return rawResult as CallToolResult;
      });

      if (!entry.retired) {
        entry.breaker.recordSuccess();
        entry.lastError = null;
      }
      return this.applyStructuredContentFallback(result);
    } catch (err) {
      if (extra.signal?.aborted) {
        if (gate.isProbe && !entry.retired) {
          entry.breaker.releaseProbe();
        }
        return {
          content: [{ type: "text", text: `上游 MCP "${entry.id}" 调用已取消` }],
          isError: true,
        };
      }

      const msg = extractErrorMessage(err);
      // MCP -32602 参数错误：原样保留脱敏后的上游参数错误，不计入熔断也不误判为瞬时故障
      if (isUpstreamInvalidParamsError(err)) {
        if (!entry.retired) {
          entry.breaker.recordSuccess();
        }
        logWarn("upstream.call_invalid_params", {
          upstream: entry.id,
          tool: route.originalName,
          err: msg,
        });
        return {
          content: [{ type: "text", text: msg }],
          isError: true,
        };
      }

      if (!entry.retired) {
        entry.breaker.recordFailure();
        entry.lastError = msg;
      }
      logWarn("upstream.call_failed", {
        upstream: entry.id,
        tool: route.originalName,
        err: msg,
      });

      const classifiedText = isNonRetryableUpstreamError(err, msg)
        ? `[上游不可用｜请勿重复重试] 上游 MCP "${entry.id}" 调用失败: ${msg}（请直接告知用户检查上游 MCP 服务或在面板刷新）`
        : `[上游瞬时故障｜可重试一次] 上游 MCP "${entry.id}" 调用失败: ${msg}（可重试一次；若仍失败，请告知用户检查上游 MCP 服务或在面板刷新）`;
      return {
        content: [{ type: "text", text: classifiedText }],
        isError: true,
      };
    }
  }

  private createEntry(id: string, upstreamCfg: UpstreamConfig): UpstreamEntry {
    return {
      id,
      config: upstreamCfg,
      breaker: new CircuitBreaker({ now: this.now }),
      client: null,
      transport: null,
      connectPromise: null,
      connectAbort: null,
      resetState: null,
      refreshPromise: null,
      refreshSeq: 0,
      rawTools: [],
      lastSyncedAt: null,
      lastError: null,
      retired: false,
    };
  }

  private initEntriesFromConfig(config: AppConfig): void {
    this.entries.clear();
    const upstreams = config.upstreams ?? {};
    for (const [id, upstreamCfg] of Object.entries(upstreams)) {
      this.entries.set(id, this.createEntry(id, upstreamCfg));
    }
  }

  private applyStructuredContentFallback(result: CallToolResult): CallToolResult {
    const content = Array.isArray(result.content) ? [...result.content] : [];
    const structured = (result as { structuredContent?: unknown }).structuredContent;
    if (structured !== undefined) {
      const hasText = content.some((item) => item && item.type === "text");
      if (!hasText) {
        let serialized: string;
        try {
          serialized = JSON.stringify(structured);
        } catch {
          serialized = String(structured);
        }
        content.push({ type: "text", text: serialized });
      }
    }
    return {
      ...result,
      content,
    };
  }

  private async refreshForColdStart(exposedName: string): Promise<void> {
    const enabledEntries = [...this.entries.values()].filter((e) => e.config.enabled);
    if (enabledEntries.length === 0) return;
    const attempted = new Set<string>();

    // 优先按工具名 prefix 定向刷新单个上游
    const matchedPrefixed = enabledEntries.filter((entry) => {
      const effectivePrefix = entry.config.prefix === undefined ? entry.id : entry.config.prefix;
      if (effectivePrefix === "") return false;
      const sanitizedPrefix = effectivePrefix.replace(/[^a-zA-Z0-9_-]/g, "_");
      return exposedName.startsWith(`${sanitizedPrefix}__`);
    });

    if (matchedPrefixed.length > 0) {
      for (const entry of matchedPrefixed) attempted.add(entry.id);
      await Promise.allSettled(matchedPrefixed.map((entry) => this.refreshEntry(entry)));
      if (!this.stopped) {
        this.rebuildRoutes();
      }
      if (this.routes.has(exposedName)) return;
    }

    // 仅在存在 prefix: "" 上游时回退并发刷新尚未尝试的无前缀上游，避免对带前缀离线上游重复等待与双倍熔断计数
    const emptyPrefixEntries = enabledEntries.filter(
      (entry) => entry.config.prefix === "" && !attempted.has(entry.id),
    );
    if (emptyPrefixEntries.length > 0) {
      await Promise.allSettled(emptyPrefixEntries.map((entry) => this.refreshEntry(entry)));
      if (!this.stopped) {
        this.rebuildRoutes();
      }
    }
  }

  private async refreshEntry(
    entry: UpstreamEntry,
    options: { force?: boolean; timeoutMs?: number } = {},
  ): Promise<boolean> {
    if (this.stopped || entry.retired || !entry.config.enabled) return false;
    if (entry.refreshPromise && !options.force) {
      return entry.refreshPromise;
    }

    const seq = entry.refreshSeq;
    let probeAcquired = false;
    let settled = false;
    const work = (async (): Promise<boolean> => {
      if (!options.force) {
        const gate = entry.breaker.canExecute();
        if (!gate.allowed) {
          logDebug("upstream.list_skipped_open", { upstream: entry.id });
          return false;
        }
        probeAcquired = gate.isProbe;
      }

      const timeoutMs =
        options.timeoutMs ?? Math.min(this.listTimeoutMs, entry.config.timeoutMs ?? this.config.defaultTimeoutMs);
      try {
        const fetched = await this.withSessionRetry(entry, timeoutMs, undefined, async ({ client }) => {
          const res = await withTimeout(
            client.listTools(undefined, { timeout: timeoutMs }),
            timeoutMs,
            `拉取上游 ${entry.id} 工具列表`,
          );
          return Array.isArray(res.tools) ? res.tools : [];
        });

        if (entry.retired || this.stopped || seq !== entry.refreshSeq) return false;

        let accepted = fetched;
        if (accepted.length > MAX_TOOLS_PER_UPSTREAM) {
          logWarn("upstream.tools_truncated", {
            upstream: entry.id,
            count: accepted.length,
            limit: MAX_TOOLS_PER_UPSTREAM,
          });
          accepted = accepted.slice(0, MAX_TOOLS_PER_UPSTREAM);
        }

        const validTools: Tool[] = [];
        for (const rawTool of accepted) {
          if (!rawTool || typeof rawTool.name !== "string" || !rawTool.name.trim()) {
            logWarn("upstream.tool_malformed", { upstream: entry.id, reason: "missing_name" });
            continue;
          }
          const normalizedSchema = normalizeInputSchema(rawTool.inputSchema);
          if (!normalizedSchema) {
            logWarn("upstream.tool_malformed", {
              upstream: entry.id,
              tool: rawTool.name,
              reason: "invalid_input_schema",
            });
            continue;
          }
          validTools.push({
            ...rawTool,
            inputSchema: normalizedSchema,
          });
        }

        entry.rawTools = validTools;
        entry.lastSyncedAt = this.now();
        entry.lastError = null;
        entry.breaker.recordSuccess();
        settled = true;
        return true;
      } catch (err) {
        if (entry.retired || this.stopped || seq !== entry.refreshSeq) return false;
        const msg = extractErrorMessage(err);
        entry.lastError = msg;
        entry.breaker.recordFailure();
        settled = true;
        logWarn("upstream.list_failed", {
          upstream: entry.id,
          url: sanitizeUrlForLog(entry.config.url),
          err: msg,
        });
        return false;
      } finally {
        if (probeAcquired && !settled && !entry.retired && seq === entry.refreshSeq) {
          entry.breaker.releaseProbe();
        }
      }
    })();

    entry.refreshPromise = work;
    try {
      return await work;
    } finally {
      if (entry.refreshPromise === work) {
        entry.refreshPromise = null;
      }
    }
  }

  private rebuildRoutes(): void {
    const nextRoutes = new Map<string, ToolRoute>();
    for (const entry of this.entries.values()) {
      if (entry.retired || !entry.config.enabled) continue;
      for (const rawTool of entry.rawTools) {
        if (!isUpstreamToolAllowed(rawTool.name, entry.config)) {
          continue;
        }
        const exposedName = computeExposedToolName(entry.id, entry.config, rawTool.name);
        if (BUILTIN_TOOL_NAMES.has(exposedName)) {
          logWarn("upstream.tool_conflict", {
            upstream: entry.id,
            tool: rawTool.name,
            exposed: exposedName,
            with: "builtin",
          });
          continue;
        }
        const existing = nextRoutes.get(exposedName);
        if (existing) {
          logWarn("upstream.tool_conflict", {
            upstream: entry.id,
            tool: rawTool.name,
            exposed: exposedName,
            with: existing.upstreamId,
          });
          continue;
        }
        nextRoutes.set(exposedName, {
          upstreamId: entry.id,
          originalName: rawTool.name,
          tool: {
            ...rawTool,
            name: exposedName,
            description: formatAggregatedToolDescription(
              entry.id,
              rawTool.description,
              entry.config.descriptionHint,
            ),
          },
        });
      }
    }
    this.routes = nextRoutes;
  }

  private async withSessionRetry<T>(
    entry: UpstreamEntry,
    timeoutMs: number,
    signal: AbortSignal | undefined,
    op: (handle: ConnectedHandle) => Promise<T>,
  ): Promise<T> {
    const handle = await this.ensureConnected(entry, timeoutMs);
    const hadSessionBefore =
      handle.transport instanceof StreamableHTTPClientTransport && Boolean(handle.transport.sessionId);
    try {
      return await op(handle);
    } catch (firstErr) {
      if (signal?.aborted) throw firstErr;
      const hadSession =
        hadSessionBefore ||
        (handle.transport instanceof StreamableHTTPClientTransport && Boolean(handle.transport.sessionId));
      if (hadSession && isSessionExpired404(firstErr)) {
        await this.resetClientOn404(entry, handle);
        if (entry.retired || this.stopped) {
          throw new Error(`上游 MCP "${entry.id}" 已停止`);
        }
        const freshHandle = await this.ensureConnected(entry, timeoutMs);
        return await op(freshHandle);
      }
      throw firstErr;
    }
  }

  private async ensureConnected(entry: UpstreamEntry, timeoutMs: number): Promise<ConnectedHandle> {
    if (entry.retired || this.stopped) {
      throw new Error(`上游 MCP "${entry.id}" 已停止`);
    }
    if (entry.client && entry.transport) {
      return { client: entry.client, transport: entry.transport };
    }
    if (entry.connectPromise) return entry.connectPromise;

    const connectAbort = new AbortController();
    entry.connectAbort = connectAbort;

    const connectWork = (async (): Promise<ConnectedHandle> => {
      const targetUrl = new URL(entry.config.url);
      const customFetch = isLoopbackUrl(targetUrl) ? createDirectFetch() : createNoRedirectFetch();
      const requestInit: RequestInit = {
        ...(entry.config.headers ? { headers: { ...entry.config.headers } } : {}),
        redirect: "error",
      };

      const transport =
        entry.config.transport === "sse"
          ? new SSEClientTransport(targetUrl, {
              fetch: customFetch,
              requestInit,
            })
          : new StreamableHTTPClientTransport(targetUrl, {
              fetch: customFetch,
              requestInit,
              reconnectionOptions: {
                maxRetries: STREAMABLE_MAX_RETRIES,
                initialReconnectionDelay: 1_000,
                maxReconnectionDelay: 30_000,
                reconnectionDelayGrowFactor: 1.5,
              },
            });

      const client = new Client({
        name: "nexus-mcp-upstream-client",
        version: VERSION,
      });

      const onAbortConnect = () => {
        void closeClientWithTimeout(client, transport, 500);
      };
      connectAbort.signal.addEventListener("abort", onAbortConnect, { once: true });

      transport.onerror = (error) => {
        if (entry.retired || this.stopped) return;
        const msg = extractErrorMessage(error);
        logWarn("upstream.transport_error", {
          upstream: entry.id,
          url: sanitizeUrlForLog(entry.config.url),
          err: msg,
        });
        // 规避 StreamableHTTPClientTransport 重连耗尽后的断流假活：计 1 次熔断失败并清理客户端引用促使下次重建
        if (/maximum reconnection attempts/i.test(msg)) {
          entry.lastError = msg;
          entry.breaker.recordFailure();
          if (entry.transport === transport) {
            entry.client = null;
            entry.transport = null;
          }
          void closeClientWithTimeout(client, transport, CLOSE_TIMEOUT_MS);
        }
      };

      transport.onclose = () => {
        if (entry.transport === transport) {
          entry.client = null;
          entry.transport = null;
        }
      };

      client.setNotificationHandler(ToolListChangedNotificationSchema, async () => {
        if (entry.retired || this.stopped || !entry.config.enabled) return;
        logInfo("upstream.tools_list_changed", { upstream: entry.id });
        const ok = await this.refreshEntry(entry);
        if (ok && !entry.retired && !this.stopped) {
          this.rebuildRoutes();
          this.onToolsChanged?.();
        }
      });

      try {
        await withTimeout(client.connect(transport), timeoutMs, `连接上游 ${entry.id}`);
      } catch (err) {
        await closeClientWithTimeout(client, transport, 1_000);
        throw err;
      } finally {
        connectAbort.signal.removeEventListener("abort", onAbortConnect);
        if (entry.connectAbort === connectAbort) {
          entry.connectAbort = null;
        }
      }

      if (entry.retired || this.stopped) {
        await closeClientWithTimeout(client, transport, 1_000);
        throw new Error(`上游 MCP "${entry.id}" 已停止`);
      }

      if (entry.client && entry.transport && entry.client !== client) {
        void closeClientWithTimeout(client, transport, 1_000);
        return { client: entry.client, transport: entry.transport };
      }

      entry.client = client;
      entry.transport = transport;
      logInfo("upstream.connected", {
        upstream: entry.id,
        transport: entry.config.transport,
        url: sanitizeUrlForLog(entry.config.url),
      });
      return { client, transport };
    })();

    entry.connectPromise = connectWork;
    try {
      return await connectWork;
    } finally {
      if (entry.connectPromise === connectWork) {
        entry.connectPromise = null;
      }
    }
  }

  /** 对同一失效 transport 做 single-flight 会话重建，避免并发 404 误杀已新建连接或跳过重试 */
  private async resetClientOn404(entry: UpstreamEntry, failedHandle: ConnectedHandle): Promise<void> {
    if (entry.resetState?.transport === failedHandle.transport) {
      return entry.resetState.promise;
    }
    if (entry.transport !== failedHandle.transport) {
      return;
    }

    logWarn("upstream.session_expired_404", {
      upstream: entry.id,
      url: sanitizeUrlForLog(entry.config.url),
    });

    entry.client = null;
    entry.transport = null;

    const resetPromise = closeClientWithTimeout(
      failedHandle.client,
      failedHandle.transport,
      CLOSE_TIMEOUT_MS,
    ).finally(() => {
      if (entry.resetState?.promise === resetPromise) {
        entry.resetState = null;
      }
    });

    entry.resetState = {
      transport: failedHandle.transport,
      promise: resetPromise,
    };
    await resetPromise;
  }
}
