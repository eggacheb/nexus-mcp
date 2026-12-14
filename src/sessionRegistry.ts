import { randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import type { IncomingMessage, ServerResponse } from "node:http";
import path from "node:path";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import type { AppConfig } from "./config.js";
import { headerString, readBody, redactLogField, SECURITY_HEADERS, sendRpcError } from "./httpHelpers.js";
import { logDebug, logInfo, logWarn } from "./log.js";
import type { IssueMediaLinkInput } from "./mediaLinks.js";
import { createServer } from "./server.js";
import type { UpstreamResultTransformer } from "./server.js";
import { createToolCallStore } from "./toolCalls.js";
import type { ToolCallStore } from "./toolCalls.js";
import type { UpstreamManager } from "./upstreamManager.js";
import {
  applyWebMetaInPlace,
  compactWebMeta,
  loadSanitizedWebMetaFromDisk,
  mergeWebSessionMeta,
} from "./webSessionMeta.js";
import type { SessionWebMeta, WebSessionInput } from "./webSessionMeta.js";

/** 请求体上限，与传输层默认值一致；超出直接 413，不进入解析 */
const MAX_BODY_BYTES = 4 * 1024 * 1024;
const SESSION_HEADER = "mcp-session-id";
/** 空闲超过这个时长且没有任何请求的会话释放内存实例，防止客户端异常断开造成泄漏 */
const IDLE_SESSION_MS = 30 * 60 * 1000;
/** 持久化会话索引保留时长（7 天）：空闲释放或重启后仍可按原 Mcp-Session-Id 透明恢复，避免云端对话因 404 卡死 */
const PERSISTED_SESSION_TTL_MS = 7 * 24 * 60 * 60 * 1000;
/** 持久化会话索引最大条数，按最近活跃时间淘汰最旧记录 */
const MAX_PERSISTED_SESSIONS = 500;
/** 恢复/活跃会话更新磁盘时间戳的最小节流间隔，避免每次请求都刷盘 */
const SESSION_TOUCH_PERSIST_MS = 60_000;
const SESSION_SWEEP_MS = 60_000;

const RPC_SESSION_GONE = -32002;
const RPC_PARSE_ERROR = -32700;
const RPC_INVALID_REQUEST = -32600;

export interface SessionSummary extends SessionWebMeta {
  sessionId: string;
  active: boolean;
  lastSeen: number;
  targetId?: string;
}

interface PersistedSessionRecord extends SessionWebMeta {
  lastSeen: number;
  targetId?: string;
}

interface Session extends SessionWebMeta {
  id?: string;
  server: McpServer;
  transport: StreamableHTTPServerTransport;
  closed: boolean;
  lastSeen: number;
  targetId?: string;
}

export interface SessionRegistryOptions {
  config: AppConfig;
  storePath: string;
  publicBaseUrl: () => string;
  issueMediaLink?: (input: IssueMediaLinkInput) => { url: string; expiresAt: number } | null;
  upstreamManager?: UpstreamManager;
  transformUpstreamResult?: UpstreamResultTransformer;
  toolCallStore?: ToolCallStore;
  now?: () => number;
}

function resolveSessionWebMeta(
  active?: Session,
  persisted?: PersistedSessionRecord,
): SessionWebMeta {
  return compactWebMeta({
    ...compactWebMeta(persisted),
    ...compactWebMeta(active),
  });
}

export function sessionIdOf(req: IncomingMessage): string | undefined {
  return headerString(req, SESSION_HEADER);
}

function hasInitializeMessage(parsed: unknown): boolean {
  const messages = Array.isArray(parsed) ? parsed : [parsed];
  return messages.some(
    (message) =>
      typeof message === "object" &&
      message !== null &&
      (message as { method?: unknown }).method === "initialize",
  );
}

function rpcControlMethods(parsed: unknown): string[] {
  const messages = Array.isArray(parsed) ? parsed : [parsed];
  const methods: string[] = [];
  for (const message of messages) {
    if (typeof message === "object" && message !== null) {
      const m = (message as { method?: unknown }).method;
      if (typeof m === "string" && m !== "tools/call") {
        methods.push(m);
      }
    }
  }
  return methods;
}

function sendSessionNotFound(res: ServerResponse, sessionId: string, method: string): void {
  logWarn("session.not_found", { sid: sessionId.slice(0, 8), method });
  sendRpcError(res, 404, RPC_SESSION_GONE, "会话不存在或已结束，请重新 initialize。");
}

function loadPersistedSessions(storePath: string, now: number): Map<string, PersistedSessionRecord> {
  const map = new Map<string, PersistedSessionRecord>();
  if (!existsSync(storePath)) return map;
  try {
    const raw: unknown = JSON.parse(readFileSync(storePath, "utf8"));
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return map;
    for (const [sid, val] of Object.entries(raw as Record<string, unknown>)) {
      if (typeof val === "number") {
        if (Number.isFinite(val) && now - val <= PERSISTED_SESSION_TTL_MS) {
          map.set(sid, { lastSeen: val });
        }
        continue;
      }
      if (val && typeof val === "object" && !Array.isArray(val)) {
        const obj = val as Record<string, unknown>;
        const lastSeen = obj.lastSeen;
        if (typeof lastSeen === "number" && Number.isFinite(lastSeen) && now - lastSeen <= PERSISTED_SESSION_TTL_MS) {
          const targetId =
            typeof obj.targetId === "string" && obj.targetId.trim() ? obj.targetId.trim() : undefined;
          const webMeta = loadSanitizedWebMetaFromDisk(obj);
          map.set(sid, {
            lastSeen,
            ...(targetId !== undefined ? { targetId } : {}),
            ...webMeta,
          });
        }
      }
    }
  } catch {
    // 损坏文件忽略，按空表启动
  }
  return map;
}

function savePersistedSessions(
  storePath: string,
  map: Map<string, PersistedSessionRecord>,
  onEvict?: (sid: string) => void,
): boolean {
  if (map.size > MAX_PERSISTED_SESSIONS) {
    const sorted = [...map.entries()].sort((a, b) => b[1].lastSeen - a[1].lastSeen);
    const kept = sorted.slice(0, MAX_PERSISTED_SESSIONS);
    const evicted = sorted.slice(MAX_PERSISTED_SESSIONS);
    map.clear();
    for (const [sid, rec] of kept) {
      map.set(sid, rec);
    }
    for (const [sid] of evicted) {
      onEvict?.(sid);
    }
  }
  const tmp = `${storePath}.tmp.${process.pid}.${Date.now()}`;
  try {
    mkdirSync(path.dirname(storePath), { recursive: true });
    const obj: Record<string, PersistedSessionRecord> = {};
    for (const [sid, rec] of map) {
      obj[sid] = {
        lastSeen: rec.lastSeen,
        ...(rec.targetId !== undefined ? { targetId: rec.targetId } : {}),
        ...compactWebMeta(rec),
      };
    }
    writeFileSync(tmp, `${JSON.stringify(obj, null, 2)}\n`, { encoding: "utf8", mode: 0o600 });
    if (process.platform !== "win32") {
      try {
        chmodSync(tmp, 0o600);
      } catch {
        // ignore
      }
    }
    renameSync(tmp, storePath);
    return true;
  } catch {
    try {
      rmSync(tmp, { force: true });
    } catch {
      // ignore
    }
    // 落盘失败不阻断正常请求
    return false;
  }
}

export class SessionRegistry {
  private readonly config: AppConfig;
  private readonly storePath: string;
  private readonly publicBaseUrl: () => string;
  private readonly issueMediaLink?: (input: IssueMediaLinkInput) => { url: string; expiresAt: number } | null;
  private readonly upstreamManager?: UpstreamManager;
  private readonly transformUpstreamResult?: UpstreamResultTransformer;
  private readonly toolCallStore: ToolCallStore;
  private readonly now: () => number;

  private readonly sessions = new Map<string, Session>();
  private readonly persistedSessions: Map<string, PersistedSessionRecord>;
  private readonly lastPersistedAt: Map<string, number>;
  private readonly resumedLogged = new Set<string>();
  private sweeper: NodeJS.Timeout | undefined;

  constructor(options: SessionRegistryOptions) {
    this.config = options.config;
    this.storePath = options.storePath;
    this.publicBaseUrl = options.publicBaseUrl;
    this.issueMediaLink = options.issueMediaLink;
    this.upstreamManager = options.upstreamManager;
    this.transformUpstreamResult = options.transformUpstreamResult;
    this.toolCallStore = options.toolCallStore ?? createToolCallStore();
    this.now = options.now ?? Date.now;
    this.persistedSessions = loadPersistedSessions(this.storePath, this.now());
    this.lastPersistedAt = new Map<string, number>();
    for (const [sid, rec] of this.persistedSessions) {
      this.lastPersistedAt.set(sid, rec.lastSeen);
    }
  }

  start(): void {
    if (this.sweeper) return;
    this.sweeper = setInterval(() => {
      void this.sweepIdle();
    }, SESSION_SWEEP_MS);
    this.sweeper.unref();
  }

  count(): number {
    return this.sessions.size;
  }

  /** 列出全部活跃与有效持久化会话摘要（按最近活跃时间倒序） */
  listSessions(): SessionSummary[] {
    const now = this.now();
    // 热切换或重启后通过无状态恢复路径继续工作的会话不会驻留内存 Map，
    // 只要最近 5 分钟内有真实请求就视为活跃，避免刚活跃的会话误标“已休眠”。
    const recentActiveMs = 5 * 60_000;
    const byId = new Map<string, SessionSummary>();
    for (const [sid, rec] of this.persistedSessions) {
      if (now - rec.lastSeen > PERSISTED_SESSION_TTL_MS) continue;
      const active = this.sessions.get(sid);
      const lastSeen = active ? Math.max(active.lastSeen, rec.lastSeen) : rec.lastSeen;
      const targetId = active ? active.targetId : rec.targetId;
      const meta = resolveSessionWebMeta(active, rec);
      byId.set(sid, {
        sessionId: sid,
        active: Boolean(active) || now - lastSeen <= recentActiveMs,
        lastSeen,
        ...(targetId !== undefined ? { targetId } : {}),
        ...meta,
      });
    }
    for (const [sid, session] of this.sessions) {
      if (byId.has(sid)) continue;
      byId.set(sid, {
        sessionId: sid,
        active: true,
        lastSeen: session.lastSeen,
        ...(session.targetId !== undefined ? { targetId: session.targetId } : {}),
        ...compactWebMeta(session),
      });
    }
    return [...byId.values()].sort((a, b) => b.lastSeen - a.lastSeen);
  }

  /** 清理全部休眠的历史会话（保留内存活跃与最近 5 分钟内刚活跃的会话） */
  pruneInactiveSessions(): number {
    const now = this.now();
    const recentActiveMs = 5 * 60_000;
    let removed = 0;
    for (const [sid, rec] of [...this.persistedSessions.entries()]) {
      if (this.sessions.has(sid)) continue;
      if (now - rec.lastSeen <= recentActiveMs) continue;
      this.persistedSessions.delete(sid);
      removed += 1;
    }
    if (removed > 0) {
      this.persistSessionsNow();
    }
    return removed;
  }

  /** 读取指定会话当前绑定的工作目标 ID（同时覆盖活跃会话与空闲回收后的持久化会话） */
  getSessionTarget(sid: string): string | undefined {
    const active = this.sessions.get(sid);
    if (active) return active.targetId;
    if (!this.hasValidPersistedSession(sid)) return undefined;
    return this.persistedSessions.get(sid)?.targetId;
  }

  /** 为指定会话绑定或清除工作目标并立即同步到磁盘；会话不存在时返回 false */
  setSessionTarget(sid: string, targetId: string | null): boolean {
    const trimmedSid = typeof sid === "string" ? sid.trim() : "";
    if (!trimmedSid) return false;
    const active = this.sessions.get(trimmedSid);
    const hasPersisted = this.hasValidPersistedSession(trimmedSid);
    if (!active && !hasPersisted) return false;

    const normalizedTarget =
      targetId === null ? undefined : targetId.trim() ? targetId.trim() : undefined;

    if (active) {
      if (normalizedTarget !== undefined) {
        active.targetId = normalizedTarget;
      } else {
        delete active.targetId;
      }
    }

    const existing = this.persistedSessions.get(trimmedSid);
    const lastSeen = active?.lastSeen ?? existing?.lastSeen ?? this.now();
    const meta = resolveSessionWebMeta(active, existing);
    if (active) {
      applyWebMetaInPlace(active, meta);
    }
    this.persistedSessions.set(trimmedSid, {
      lastSeen,
      ...(normalizedTarget !== undefined ? { targetId: normalizedTarget } : {}),
      ...meta,
    });
    this.persistSessionsNow();
    return true;
  }

  /** 读取指定会话关联的网页对话元数据；会话不存在时返回 undefined */
  getSessionMeta(sid: string): SessionWebMeta | undefined {
    const trimmedSid = typeof sid === "string" ? sid.trim() : "";
    if (!trimmedSid) return undefined;
    const active = this.sessions.get(trimmedSid);
    const hasPersisted = this.hasValidPersistedSession(trimmedSid);
    if (!active && !hasPersisted) return undefined;
    const persisted = hasPersisted ? this.persistedSessions.get(trimmedSid) : undefined;
    return resolveSessionWebMeta(active, persisted);
  }

  /** 更新或清空指定会话的网页对话元数据并立即刷盘；会话不存在返回 false */
  setSessionMeta(sid: string, patch: WebSessionInput | null): boolean {
    const trimmedSid = typeof sid === "string" ? sid.trim() : "";
    if (!trimmedSid) return false;
    const active = this.sessions.get(trimmedSid);
    const hasPersisted = this.hasValidPersistedSession(trimmedSid);
    if (!active && !hasPersisted) return false;

    const existing = hasPersisted ? this.persistedSessions.get(trimmedSid) : undefined;
    const currentMeta = resolveSessionWebMeta(active, existing);
    const nextMeta = mergeWebSessionMeta(currentMeta, patch);

    if (active) {
      applyWebMetaInPlace(active, nextMeta);
    }

    const lastSeen = active?.lastSeen ?? existing?.lastSeen ?? this.now();
    const targetId = active ? active.targetId : existing?.targetId;
    this.persistedSessions.set(trimmedSid, {
      lastSeen,
      ...(targetId !== undefined ? { targetId } : {}),
      ...nextMeta,
    });
    this.persistSessionsNow();
    return true;
  }

  /** 主动终止指定会话（关闭活跃实例并从持久化索引遗忘）；会话不存在返回 false */
  async terminateSession(sid: string): Promise<boolean> {
    const trimmedSid = typeof sid === "string" ? sid.trim() : "";
    if (!trimmedSid) return false;
    const active = this.sessions.get(trimmedSid);
    if (active) {
      await this.releaseSession(active, "client");
      this.toolCallStore.abortSession(trimmedSid, "会话已终止");
      return true;
    }
    if (this.hasValidPersistedSession(trimmedSid)) {
      this.forgetSession(trimmedSid);
      this.toolCallStore.abortSession(trimmedSid, "会话已终止");
      return true;
    }
    return false;
  }

  /** 向全部活跃内存会话扇出 notifications/tools/list_changed（跳过已关闭会话并隔离单会话异常） */
  notifyToolsListChanged(): void {
    for (const session of [...this.sessions.values()]) {
      if (session.closed) continue;
      try {
        void Promise.resolve(session.server.sendToolListChanged()).catch((error: unknown) => {
          logDebug("session.notify_tools_failed", {
            sid: session.id ? session.id.slice(0, 8) : "unknown",
            err: redactLogField(error instanceof Error ? error.message : String(error), this.config.token, 120),
          });
        });
      } catch (error) {
        logDebug("session.notify_tools_failed", {
          sid: session.id ? session.id.slice(0, 8) : "unknown",
          err: redactLogField(error instanceof Error ? error.message : String(error), this.config.token, 120),
        });
      }
    }
  }

  /**
   * 释放全部内存会话并刷盘保留 persistedSessions 索引（重启/热切换默认保留历史会话）。
   */
  async stop(): Promise<void> {
    if (this.sweeper) {
      clearInterval(this.sweeper);
      this.sweeper = undefined;
    }
    // 先刷盘保存最新持久化会话索引，再释放内存实例（防止停机中途异常丢失 60 秒节流窗内的活跃时间）
    this.persistSessionsNow();
    for (const session of [...this.sessions.values()]) {
      await this.releaseSession(session, "shutdown");
    }
    this.sessions.clear();
    this.toolCallStore.abortAll("服务已停止");
  }

  /**
   * 显式吊销并清空全部活跃与持久化会话，返回关闭的活跃会话数量。
   */
  async revokeAll(): Promise<number> {
    const activeSessions = [...this.sessions.values()];
    this.persistedSessions.clear();
    this.lastPersistedAt.clear();
    this.resumedLogged.clear();
    for (const session of activeSessions) {
      await this.releaseSession(session, "client");
    }
    this.sessions.clear();
    this.toolCallStore.abortAll("会话授权已吊销");
    this.persistSessionsNow();
    return activeSessions.length;
  }

  /**
   * 空闲扫描：释放超 30 分钟空闲的内存实例（保留持久化索引），清理超 7 天过期持久化记录。
   */
  async sweepIdle(): Promise<void> {
    const now = this.now();
    const releases: Promise<void>[] = [];
    for (const session of [...this.sessions.values()]) {
      if (now - session.lastSeen > IDLE_SESSION_MS) {
        // 仅释放内存中的 transport/server 实例，保留 persistedSessions 以便云端对话稍后透明恢复
        releases.push(this.releaseSession(session, "idle"));
      }
    }
    if (releases.length > 0) {
      await Promise.all(releases);
    }
    let changed = false;
    for (const [sid, rec] of [...this.persistedSessions]) {
      if (now - rec.lastSeen > PERSISTED_SESSION_TTL_MS) {
        this.persistedSessions.delete(sid);
        this.lastPersistedAt.delete(sid);
        this.resumedLogged.delete(sid);
        changed = true;
      }
    }
    if (changed) this.persistSessionsNow();
  }

  /**
   * 兼容 Gemini 后端清理会话时发无凭据 DELETE /mcp：仅在配置了令牌、未带 Authorization 头
   * 且携带已存在的真实 122-bit 随机 Mcp-Session-Id 时立即释放对应会话并返回 true；
   * 未知 sid 或携带凭据时返回 false，交由后续鉴权处理。
   */
  async tryUnauthenticatedDelete(req: IncomingMessage, res: ServerResponse): Promise<boolean> {
    if (
      !this.config.token ||
      (req.method ?? "GET").toUpperCase() !== "DELETE" ||
      Boolean(headerString(req, "authorization"))
    ) {
      return false;
    }
    const sid = sessionIdOf(req);
    if (!sid) return false;

    const active = this.sessions.get(sid);
    if (active) {
      await this.releaseSession(active, "client");
      res.writeHead(200, SECURITY_HEADERS);
      res.end();
      return true;
    }
    if (this.hasValidPersistedSession(sid)) {
      this.deletePersistedSession(sid, res);
      return true;
    }
    return false;
  }

  private deletePersistedSession(sid: string, res: ServerResponse): void {
    this.forgetSession(sid);
    this.toolCallStore.abortSession(sid, "会话已终止");
    res.writeHead(200, SECURITY_HEADERS);
    res.end();
  }

  /**
   * 处理通过鉴权后的 /mcp 请求（POST / GET / DELETE）。
   */
  async handleMcpRequest(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const method = (req.method ?? "GET").toUpperCase();
    if (method !== "POST" && method !== "GET" && method !== "DELETE") {
      sendRpcError(res, 405, RPC_INVALID_REQUEST, `MCP 端点不接受 ${method}`, {
        Allow: "GET, POST, DELETE",
      });
      return;
    }

    const sessionId = sessionIdOf(req);
    if (method === "POST") {
      await this.handlePostRequest(req, res, sessionId);
      return;
    }
    await this.handleGetOrDeleteRequest(req, res, method, sessionId);
  }

  private logRpcMethods(sidLabel: string, parsed: unknown): void {
    for (const rpcMethod of rpcControlMethods(parsed)) {
      logDebug("mcp.rpc", {
        sid: sidLabel,
        method: redactLogField(rpcMethod, this.config.token, 80),
      });
    }
  }

  private async handlePostRequest(
    req: IncomingMessage,
    res: ServerResponse,
    sessionId: string | undefined,
  ): Promise<void> {
    let raw: string;
    try {
      raw = await readBody(req, MAX_BODY_BYTES);
    } catch (error) {
      const isTooLarge =
        typeof error === "object" &&
        error !== null &&
        (error as { payloadTooLarge?: unknown }).payloadTooLarge === true;
      sendRpcError(
        res,
        isTooLarge ? 413 : 400,
        RPC_INVALID_REQUEST,
        isTooLarge ? (error as Error).message : "读取请求体失败。",
      );
      return;
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      sendRpcError(res, 400, RPC_PARSE_ERROR, "请求体不是合法 JSON。");
      return;
    }

    if (sessionId) {
      const existing = this.sessions.get(sessionId);
      if (!existing) {
        if (hasInitializeMessage(parsed)) {
          // 客户端带着旧/已失效的 Mcp-Session-Id 重试 initialize 时忽略旧头，直接签发新会话
          delete req.headers[SESSION_HEADER];
        } else if (this.hasValidPersistedSession(sessionId)) {
          await this.handleResumedPost(req, res, parsed, sessionId);
          return;
        } else {
          sendSessionNotFound(res, sessionId, "POST");
          return;
        }
      } else {
        existing.lastSeen = this.now();
        this.touchPersistedSession(sessionId, existing.lastSeen);
        this.logRpcMethods(sessionId.slice(0, 8), parsed);
        await existing.transport.handleRequest(req, res, parsed);
        return;
      }
    }

    if (!hasInitializeMessage(parsed)) {
      sendRpcError(res, 400, RPC_INVALID_REQUEST, `缺少 ${SESSION_HEADER} 头，只有 initialize 请求可以不带头。`);
      return;
    }

    this.logRpcMethods("init", parsed);
    const session = this.createSession();
    try {
      await session.server.connect(session.transport);
      await session.transport.handleRequest(req, res, parsed);
    } catch (error) {
      await this.releaseSession(session, "init_failed");
      throw error;
    }
    if (session.id) {
      logInfo("session.open", { sid: session.id.slice(0, 8), active: this.sessions.size });
    } else {
      // initialize 没走完（客户端中断或协议错误），别把孤儿实例留在表外
      await this.releaseSession(session, "init_failed");
    }
  }

  private async handleGetOrDeleteRequest(
    req: IncomingMessage,
    res: ServerResponse,
    method: "GET" | "DELETE",
    sessionId: string | undefined,
  ): Promise<void> {
    if (!sessionId) {
      sendRpcError(res, 400, RPC_INVALID_REQUEST, `缺少 ${SESSION_HEADER} 头。`);
      return;
    }
    const existing = this.sessions.get(sessionId);
    if (!existing) {
      if (method === "DELETE" && this.hasValidPersistedSession(sessionId)) {
        this.deletePersistedSession(sessionId, res);
        return;
      }
      if (method === "GET" && this.hasValidPersistedSession(sessionId)) {
        // 已持久化恢复的会话不提供长连 SSE 流；按 MCP Streamable HTTP 规范返回 405 而非 404，
        // 避免客户端误判会话已终止并锁死原对话。
        sendRpcError(res, 405, RPC_INVALID_REQUEST, "已恢复的会话不支持 SSE 监听，请继续使用 POST。", {
          Allow: "POST, DELETE",
        });
        return;
      }
      sendSessionNotFound(res, sessionId, method);
      return;
    }
    existing.lastSeen = this.now();
    if (method === "GET") {
      const sidShort = sessionId.slice(0, 8);
      logDebug("sse.open", { sid: sidShort });
      res.once("close", () => {
        logDebug("sse.close", { sid: sidShort });
      });
    }
    await existing.transport.handleRequest(req, res);
  }

  private persistSessionsNow(): void {
    const saved = savePersistedSessions(this.storePath, this.persistedSessions, (evictedSid) => {
      this.resumedLogged.delete(evictedSid);
      this.lastPersistedAt.delete(evictedSid);
    });
    if (saved) {
      for (const [sid, rec] of this.persistedSessions) {
        this.lastPersistedAt.set(sid, rec.lastSeen);
      }
    }
  }

  private rememberSession(id: string): void {
    const now = this.now();
    const active = this.sessions.get(id);
    const existing = this.persistedSessions.get(id);
    const targetId = active?.targetId ?? existing?.targetId;
    const meta = resolveSessionWebMeta(active, existing);
    if (active) {
      applyWebMetaInPlace(active, meta);
    }
    this.persistedSessions.set(id, {
      lastSeen: now,
      ...(targetId !== undefined ? { targetId } : {}),
      ...meta,
    });
    this.persistSessionsNow();
  }

  private forgetSession(id: string): void {
    this.resumedLogged.delete(id);
    this.lastPersistedAt.delete(id);
    if (this.persistedSessions.delete(id)) {
      this.persistSessionsNow();
    }
  }

  private hasValidPersistedSession(id: string): boolean {
    const rec = this.persistedSessions.get(id);
    if (rec === undefined) return false;
    if (this.now() - rec.lastSeen > PERSISTED_SESSION_TTL_MS) {
      this.forgetSession(id);
      return false;
    }
    return true;
  }

  private touchPersistedSession(id: string, now: number): void {
    const active = this.sessions.get(id);
    const existing = this.persistedSessions.get(id);
    const targetId = active ? active.targetId : existing?.targetId;
    const meta = resolveSessionWebMeta(active, existing);
    if (active) {
      applyWebMetaInPlace(active, meta);
    }
    this.persistedSessions.set(id, {
      lastSeen: now,
      ...(targetId !== undefined ? { targetId } : {}),
      ...meta,
    });
    const lastSaved = this.lastPersistedAt.get(id);
    if (lastSaved === undefined || now - lastSaved >= SESSION_TOUCH_PERSIST_MS) {
      this.persistSessionsNow();
    }
  }

  private async releaseSession(
    session: Session,
    reason: "client" | "idle" | "shutdown" | "init_failed" = "client",
  ): Promise<void> {
    const sid = session.id;
    if (sid) {
      this.sessions.delete(sid);
      if (reason === "client" || reason === "init_failed") {
        this.forgetSession(sid);
        this.toolCallStore.abortSession(sid, "会话已终止");
      } else if (reason === "shutdown") {
        this.toolCallStore.abortSession(sid, "服务已停止");
      }
    }
    if (session.closed) return;
    session.closed = true;
    if (sid) {
      logInfo("session.close", { sid: sid.slice(0, 8), reason, active: this.sessions.size });
    }
    try {
      await session.server.close();
    } catch {
      // 连接已经断开，这里不需要再报
    }
  }

  private createSession(): Session {
    let session!: Session;
    const transport = new StreamableHTTPServerTransport({
      sessionIdGenerator: () => randomUUID(),
      onsessioninitialized: (id) => {
        session.id = id;
        this.sessions.set(id, session);
        this.rememberSession(id);
      },
      onsessionclosed: () => {
        void this.releaseSession(session, "client");
      },
    });
    transport.onclose = () => {
      // 仅客户端显式 DELETE（onsessionclosed）或初始化失败才遗忘持久化会话；
      // 停机/重启或空闲回收只释放内存实例，保留 persistedSessions 以便原对话透明恢复。
      void this.releaseSession(session, "shutdown");
    };
    transport.onerror = (error) => {
      logWarn("session.error", {
        sid: session.id ? session.id.slice(0, 8) : "init",
        err: redactLogField(error.message, this.config.token, 200),
      });
    };
    session = {
      server: createServer(this.config, {
        sessionId: () => session.id,
        baseUrl: this.publicBaseUrl(),
        issueMediaLink: this.issueMediaLink,
        upstreamManager: this.upstreamManager,
        transformUpstreamResult: this.transformUpstreamResult,
        toolCallStore: this.toolCallStore,
        getSessionTarget: () => (session.id ? this.getSessionTarget(session.id) : session.targetId),
        setSessionTarget: (targetId: string | null) => {
          if (session.id) {
            this.setSessionTarget(session.id, targetId);
          } else if (targetId === null) {
            delete session.targetId;
          } else {
            session.targetId = targetId;
          }
        },
        getSessionMeta: () =>
          session.id ? this.getSessionMeta(session.id) : compactWebMeta(session),
        setSessionMeta: (patch: WebSessionInput | null) => {
          if (session.id) {
            this.setSessionMeta(session.id, patch);
          } else {
            const next = mergeWebSessionMeta(compactWebMeta(session), patch);
            applyWebMetaInPlace(session, next);
          }
        },
      }),
      transport,
      closed: false,
      lastSeen: this.now(),
    };
    return session;
  }

  private async handleResumedPost(
    req: IncomingMessage,
    res: ServerResponse,
    parsed: unknown,
    sessionId: string,
  ): Promise<void> {
    this.touchPersistedSession(sessionId, this.now());
    if (!this.resumedLogged.has(sessionId)) {
      this.resumedLogged.add(sessionId);
      logInfo("session.resume", { sid: sessionId.slice(0, 8) });
    }
    this.logRpcMethods(sessionId.slice(0, 8), parsed);
    const transport = new StreamableHTTPServerTransport({ sessionIdGenerator: undefined });
    const server = createServer(this.config, {
      sessionId: () => sessionId,
      baseUrl: this.publicBaseUrl(),
      issueMediaLink: this.issueMediaLink,
      upstreamManager: this.upstreamManager,
      transformUpstreamResult: this.transformUpstreamResult,
      toolCallStore: this.toolCallStore,
      getSessionTarget: () => this.getSessionTarget(sessionId),
      setSessionTarget: (targetId: string | null) => {
        this.setSessionTarget(sessionId, targetId);
      },
      getSessionMeta: () => this.getSessionMeta(sessionId),
      setSessionMeta: (patch: WebSessionInput | null) => {
        this.setSessionMeta(sessionId, patch);
      },
    });
    try {
      await server.connect(transport);
      res.setHeader(SESSION_HEADER, sessionId);
      await transport.handleRequest(req, res, parsed);
    } finally {
      await server.close().catch(() => undefined);
    }
  }
}
