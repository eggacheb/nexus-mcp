import { randomBytes, randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import type { IncomingMessage, Server, ServerResponse } from "node:http";
import path from "node:path";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import type { AppConfig } from "./config.js";
import { configFilePath } from "./config.js";
import { closeExecutor } from "./executor.js";
import { GoogleCidrMatcher } from "./googleCidr.js";
import {
  extractClientIp,
  hasProxyForwardingHeaders,
  headerString,
  isLoopbackAddress,
  isPublicRequest,
  readBody,
  SECURITY_HEADERS,
  sendJson,
  sendStealthNotFound,
} from "./httpHelpers.js";
import { handleIconRequest, isIconPath } from "./icon.js";
import { getRuntimeIdentity } from "./status.js";
import { logDebug, logError, logInfo, logWarn, redactText, summarizeText } from "./log.js";
import type { LogFieldValue } from "./log.js";
import { OAuthProvider, safeEqual } from "./oauth.js";
import type { PairingStatus, RevokeAllResult } from "./oauth.js";
import { createServer } from "./server.js";

const MCP_PATH = "/mcp";
/** 健康检查：无鉴权，面板可达性探测与排障（公网/本地）都打这里 */
const HEALTH_PATH = "/health";
/** 请求体上限，与传输层默认值一致；超出直接 413，不进入解析 */
const MAX_BODY_BYTES = 4 * 1024 * 1024;
const LISTEN_HOST = "127.0.0.1";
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
/** /mcp 错误凭据（invalid_token）按 IP 独立滑动窗口防爆破锁定：每分钟超 10 次锁 5 分钟 */
const INVALID_TOKEN_WINDOW_MS = 60_000;
const INVALID_TOKEN_LIMIT = 10;
const INVALID_TOKEN_LOCK_MS = 5 * 60 * 1000;

/** JSON-RPC 自定义错误码，落在服务端保留区间 -32000~-32099 */
const RPC_AUTH_FAILED = -32001;
const RPC_SESSION_GONE = -32002;
const RPC_PARSE_ERROR = -32700;
const RPC_INVALID_REQUEST = -32600;
const RPC_INTERNAL_ERROR = -32603;

interface Session {
  id?: string;
  server: McpServer;
  transport: StreamableHTTPServerTransport;
  closed: boolean;
  lastSeen: number;
}

export interface McpService {
  start(): Promise<void>;
  stop(options?: { preserveSessions?: boolean }): Promise<void>;
  isRunning(): boolean;
  port(): number;
  url(): string;
  sessionCount(): number;
  /** OAuth 授权入口状态，面板直接展示 */
  oauthInfo(): { available: boolean; url: string };
  /** 进程内随机生成的公网 /health 探针令牌（供面板可达性探测透传，严禁入日志） */
  probeToken(): string;
  /** 公网入口门禁拦截计数（不含静态图标 404） */
  ingressBlockedCount(): number;
  /** 当前配对锁状态（锁定态、限时窗口截止时间戳、已授权连接器数） */
  pairingStatus(): PairingStatus;
  /** 开启 5 分钟限时配对窗口 */
  openPairingWindow(durationMs?: number): PairingStatus;
  /** 立即手动上锁配对锁 */
  lockPairing(): PairingStatus;
  /** 吊销全部 OAuth 授权并清空活跃与持久化 MCP 会话 */
  revokeAllAuth(): Promise<RevokeAllResult & { closedSessions: number }>;
  /** 由 panel.ts 同步当前活跃动态公网 URL（临时隧道 / 动态 Tailscale），供 /mcp Host/Origin 校验使用 */
  setDynamicPublicUrls(urls: string[]): void;
}

function parseHostParts(hostHeader: string | undefined): { hostname: string; port: string } | null {
  if (!hostHeader) return null;
  const trimmed = hostHeader.trim();
  if (!trimmed || /[\s/\\@]/.test(trimmed)) return null;

  if (trimmed.startsWith("[")) {
    const closeBracket = trimmed.indexOf("]");
    if (closeBracket < 0) return null;
    const rest = trimmed.slice(closeBracket + 1);
    if (rest !== "" && !/^:\d+$/.test(rest)) return null;
    const hostname = trimmed.slice(1, closeBracket).toLowerCase();
    return hostname ? { hostname, port: rest ? rest.slice(1) : "" } : null;
  }

  const colonIdx = trimmed.indexOf(":");
  if (colonIdx >= 0) {
    const portPart = trimmed.slice(colonIdx + 1);
    if (!/^\d+$/.test(portPart)) return null;
    const hostname = trimmed.slice(0, colonIdx).toLowerCase();
    return hostname ? { hostname, port: portPart } : null;
  }
  return { hostname: trimmed.toLowerCase(), port: "" };
}

function parseHostnameFromUrl(raw: string | undefined): string | null {
  const trimmed = raw?.trim();
  if (!trimmed) return null;
  try {
    const withProto = /^https?:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`;
    return new URL(withProto).hostname.toLowerCase() || null;
  } catch {
    return null;
  }
}

/**
 * 校验 Host 请求头是否指向本机回环地址，防止 token 为空时被 DNS Rebinding
 * 或不带转发头的原始 TCP 隧道（如 ssh -R / frp tcp）绕过本机直连限制。
 */
function isLoopbackHostHeader(hostHeader: string | undefined): boolean {
  const parts = parseHostParts(hostHeader);
  if (!parts) return false;
  const { hostname } = parts;
  if (hostname === "::1" || hostname === "localhost") return true;
  if (/^127(?:\.\d{1,3}){3}$/.test(hostname)) {
    return hostname.split(".").every((octet) => Number(octet) <= 255);
  }
  return false;
}

interface AuthFailure {
  status: number;
  reason: string;
  message: string;
  /** 令牌无效时带给 WWW-Authenticate 的 OAuth 错误码（RFC 6750） */
  oauthError?: string;
}

/** 脱敏提取请求来源元数据，严禁包含任何凭据或 "authorization" 字样 */
function extractRequestMeta(req: IncomingMessage, secret: string): Record<string, LogFieldValue> {
  const ua = headerString(req, "user-agent");
  const origin = headerString(req, "origin");
  const host = headerString(req, "host");
  return {
    method: req.method ?? "GET",
    ip: extractClientIp(req),
    country: headerString(req, "cf-ipcountry"),
    host: host ? summarizeText(host, 80, secret) : undefined,
    origin: origin ? summarizeText(origin, 100, secret) : undefined,
    ua: ua ? summarizeText(ua, 120, secret) : undefined,
    ray: headerString(req, "cf-ray"),
  };
}

/** debug 级别全量请求诊断字段：保留完整路径、头名清单与凭据形态，零凭据原文泄露 */
function extractDebugRequestMeta(
  req: IncomingMessage,
  pathname: string,
  status: number,
  secret: string,
): Record<string, LogFieldValue> {
  const rawCred = headerString(req, "authorization");
  const cred = !rawCred
    ? "none"
    : rawCred.toLowerCase().startsWith("bearer ")
      ? "tok"
      : "other";
  const safePath = pathname.replace(/authorization/gi, "auth");
  const hdrs = Object.keys(req.headers)
    .filter((k) => k.toLowerCase() !== "x-nexus-probe")
    .map((k) => (k.toLowerCase() === "authorization" ? "auth-hdr" : k.toLowerCase()))
    .sort()
    .join(",");
  const sid = sessionIdOf(req);
  const accept = headerString(req, "accept");
  const ctype = headerString(req, "content-type");
  return {
    ...extractRequestMeta(req, secret),
    path: summarizeText(safePath, 120, secret),
    status,
    cred,
    sid: sid ? sid.slice(0, 8) : undefined,
    accept: accept ? summarizeText(accept, 80, secret) : undefined,
    ctype: ctype ? summarizeText(ctype, 60, secret) : undefined,
    hdrs: hdrs ? summarizeText(hdrs, 200, secret) : undefined,
  };
}

/** 日志只记录状态码与原因码；令牌、Authorization 头一律不进日志 */
function checkAuth(req: IncomingMessage, config: AppConfig, oauth: OAuthProvider): AuthFailure | null {
  const remote = req.socket.remoteAddress;

  if (!config.token) {
    if (!isLoopbackAddress(remote)) {
      return {
        status: 403,
        reason: "non_loopback",
        message: `配置里没有令牌，只接受本机连接；拒绝来自 ${remote ?? "未知地址"} 的请求。`,
      };
    }
    if (hasProxyForwardingHeaders(req)) {
      return {
        status: 403,
        reason: "proxy_header",
        message: "配置里没有令牌，只接受本机直连；拒绝经隧道或反向代理转发的请求。",
      };
    }
    if (!isLoopbackHostHeader(req.headers.host)) {
      return {
        status: 403,
        reason: "invalid_host",
        message: "配置里没有令牌，只接受本机直连；拒绝非本机 Host 头的请求。",
      };
    }
    return null;
  }

  const header = req.headers.authorization;
  if (!header) {
    return { status: 401, reason: "missing_credentials", message: "缺少 Authorization 请求头，需要 Bearer 令牌。" };
  }
  const [scheme, value] = header.split(" ");
  if (!scheme || scheme.toLowerCase() !== "bearer" || !value) {
    return { status: 401, reason: "invalid_scheme", message: "Authorization 头格式不对，需要写成 Bearer <令牌>。" };
  }
  if (safeEqual(value, config.token)) {
    return null;
  }
  // 静态令牌不匹配时再试 OAuth 访问令牌，两条鉴权路并存
  if (oauth.validateAccessToken(value)) {
    return null;
  }
  return {
    status: 401,
    reason: "invalid_token",
    message: "令牌不正确：既不是静态 Bearer 令牌，也不是有效的 OAuth 访问令牌。",
    oauthError: "invalid_token",
  };
}

function sendRpcError(
  res: ServerResponse,
  status: number,
  code: number,
  message: string,
  headers: Record<string, string> = {},
): void {
  sendJson(res, status, { jsonrpc: "2.0", error: { code, message }, id: null }, headers);
}

function sendSessionNotFound(res: ServerResponse, sessionId: string, method: string): void {
  logWarn("session.not_found", { sid: sessionId.slice(0, 8), method });
  sendRpcError(res, 404, RPC_SESSION_GONE, "会话不存在或已结束，请重新 initialize。");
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

function sessionIdOf(req: IncomingMessage): string | undefined {
  const raw = req.headers[SESSION_HEADER];
  if (Array.isArray(raw)) return raw[0];
  return raw;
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

async function releaseSession(
  session: Session,
  sessions: Map<string, Session>,
  reason: "client" | "idle" | "shutdown" | "init_failed" = "client",
  onForget?: (id: string) => void,
): Promise<void> {
  const sid = session.id;
  if (sid) {
    sessions.delete(sid);
    if (reason === "client" || reason === "init_failed") {
      onForget?.(sid);
    }
  }
  if (session.closed) return;
  session.closed = true;
  if (sid) {
    logInfo("session.close", { sid: sid.slice(0, 8), reason, active: sessions.size });
  }
  try {
    await session.server.close();
  } catch {
    // 连接已经断开，这里不需要再报
  }
}

function createSession(
  config: AppConfig,
  sessions: Map<string, Session>,
  baseUrl: string,
  onRemember: (id: string) => void,
  onForget: (id: string) => void,
): Session {
  let session!: Session;
  const transport = new StreamableHTTPServerTransport({
    sessionIdGenerator: () => randomUUID(),
    onsessioninitialized: (id) => {
      session.id = id;
      sessions.set(id, session);
      onRemember(id);
    },
    onsessionclosed: () => {
      void releaseSession(session, sessions, "client", onForget);
    },
  });
  transport.onclose = () => {
    // 仅客户端显式 DELETE（onsessionclosed）或初始化失败才遗忘持久化会话；
    // 停机/重启或空闲回收只释放内存实例，保留 persistedSessions 以便原对话透明恢复。
    void releaseSession(session, sessions, "shutdown");
  };
  transport.onerror = (error) => {
    logWarn("session.error", {
      sid: session.id ? session.id.slice(0, 8) : "init",
      err: error.message,
    });
  };
  session = {
    server: createServer(config, { sessionId: () => session.id, baseUrl }),
    transport,
    closed: false,
    lastSeen: Date.now(),
  };
  return session;
}

function loadPersistedSessions(storePath: string): Map<string, number> {
  const map = new Map<string, number>();
  if (!existsSync(storePath)) return map;
  try {
    const raw = JSON.parse(readFileSync(storePath, "utf8")) as Record<string, unknown>;
    const now = Date.now();
    for (const [sid, ts] of Object.entries(raw)) {
      if (typeof ts === "number" && now - ts <= PERSISTED_SESSION_TTL_MS) {
        map.set(sid, ts);
      }
    }
  } catch {
    // 损坏文件忽略，按空表启动
  }
  return map;
}

function savePersistedSessions(
  storePath: string,
  map: Map<string, number>,
  onEvict?: (sid: string) => void,
): boolean {
  if (map.size > MAX_PERSISTED_SESSIONS) {
    const sorted = [...map.entries()].sort((a, b) => b[1] - a[1]);
    const kept = sorted.slice(0, MAX_PERSISTED_SESSIONS);
    const evicted = sorted.slice(MAX_PERSISTED_SESSIONS);
    map.clear();
    for (const [sid, ts] of kept) {
      map.set(sid, ts);
    }
    for (const [sid] of evicted) {
      onEvict?.(sid);
    }
  }
  const tmp = `${storePath}.tmp.${process.pid}.${Date.now()}`;
  try {
    mkdirSync(path.dirname(storePath), { recursive: true });
    const obj: Record<string, number> = {};
    for (const [sid, ts] of map) {
      obj[sid] = ts;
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

export function createMcpService(config: AppConfig): McpService {
  const sessions = new Map<string, Session>();
  const probeSecret = randomBytes(24).toString("base64url");
  let listener: Server | undefined;
  let actualPort = config.port;
  let ready = false;
  let sweeper: NodeJS.Timeout | undefined;

  /** 对外公布的 base：配了隧道用隧道地址，否则本机地址；OAuth 元数据与授权入口都从这里拼 */
  function publicBaseUrl(): string {
    const tunnel = config.tunnelUrl?.trim();
    if (tunnel) {
      const withProto = /^https?:\/\//i.test(tunnel) ? tunnel : `https://${tunnel}`;
      return withProto.replace(/\/+$/, "");
    }
    return `http://127.0.0.1:${actualPort}`;
  }

  // OAuth 与活跃会话索引均与 config.json 放同一目录，热切换重启后可透明恢复未关闭的历史会话
  const configDir = path.dirname(configFilePath());
  const oauthStorePath = path.join(configDir, "oauth-store.json");
  const sessionsStorePath = path.join(configDir, "sessions-store.json");
  const googleCidr = new GoogleCidrMatcher({
    cachePath: path.join(configDir, "google-cidr-cache.json"),
    sourceUrl: process.env.NEXUS_GOOGLE_CIDR_URL?.trim() || undefined,
  });
  let blockedCount = 0;
  let dynamicPublicUrls: string[] = [];
  const invalidTokenHits = new Map<string, number[]>();
  const invalidTokenLockedUntil = new Map<string, number>();
  const persistedSessions = loadPersistedSessions(sessionsStorePath);
  const lastPersistedAt = new Map<string, number>(persistedSessions);
  const resumedLogged = new Set<string>();

  function persistSessionsNow(): void {
    const saved = savePersistedSessions(sessionsStorePath, persistedSessions, (evictedSid) => {
      resumedLogged.delete(evictedSid);
      lastPersistedAt.delete(evictedSid);
    });
    if (saved) {
      for (const [sid, ts] of persistedSessions) {
        lastPersistedAt.set(sid, ts);
      }
    }
  }

  function rememberSession(id: string): void {
    const now = Date.now();
    persistedSessions.set(id, now);
    persistSessionsNow();
  }

  function forgetSession(id: string): void {
    resumedLogged.delete(id);
    lastPersistedAt.delete(id);
    if (persistedSessions.delete(id)) {
      persistSessionsNow();
    }
  }

  function hasValidPersistedSession(id: string): boolean {
    const ts = persistedSessions.get(id);
    if (ts === undefined) return false;
    if (Date.now() - ts > PERSISTED_SESSION_TTL_MS) {
      forgetSession(id);
      return false;
    }
    return true;
  }

  function touchPersistedSession(id: string, now: number): void {
    persistedSessions.set(id, now);
    const lastSaved = lastPersistedAt.get(id);
    if (lastSaved === undefined || now - lastSaved >= SESSION_TOUCH_PERSIST_MS) {
      persistSessionsNow();
    }
  }

  const oauth = new OAuthProvider({
    approvalSecret: () => config.token,
    publicBaseUrl,
    storePath: oauthStorePath,
  });

  function url(): string {
    return `http://${LISTEN_HOST}:${actualPort}${MCP_PATH}`;
  }

  /** 任何要写日志或回给客户端的动态文本都先过这道，防止令牌从查询串之类的地方漏出去 */
  function safeText(message: string): string {
    return redactText(message, config.token);
  }

  function sweepIdleSessions(): void {
    const now = Date.now();
    for (const session of [...sessions.values()]) {
      if (now - session.lastSeen > IDLE_SESSION_MS) {
        // 仅释放内存中的 transport/server 实例，保留 persistedSessions 以便云端对话稍后透明恢复
        void releaseSession(session, sessions, "idle");
      }
    }
    let changed = false;
    for (const [sid, ts] of [...persistedSessions]) {
      if (now - ts > PERSISTED_SESSION_TTL_MS) {
        persistedSessions.delete(sid);
        lastPersistedAt.delete(sid);
        resumedLogged.delete(sid);
        changed = true;
      }
    }
    if (changed) persistSessionsNow();
  }

  async function handleResumedPost(
    req: IncomingMessage,
    res: ServerResponse,
    parsed: unknown,
    sessionId: string,
  ): Promise<void> {
    touchPersistedSession(sessionId, Date.now());
    if (!resumedLogged.has(sessionId)) {
      resumedLogged.add(sessionId);
      logInfo("session.resume", { sid: sessionId.slice(0, 8) });
    }
    for (const rpcMethod of rpcControlMethods(parsed)) {
      logDebug("mcp.rpc", { sid: sessionId.slice(0, 8), method: rpcMethod });
    }
    const transport = new StreamableHTTPServerTransport({ sessionIdGenerator: undefined });
    const server = createServer(config, { sessionId: () => sessionId, baseUrl: publicBaseUrl() });
    await server.connect(transport);
    res.setHeader(SESSION_HEADER, sessionId);
    try {
      await transport.handleRequest(req, res, parsed);
    } finally {
      await server.close().catch(() => undefined);
    }
  }

  /** 入口门禁（google 模式）按路径返回要求的精确 User-Agent；返回 null 表示该路径不允许公网访问 */
  function requiredGoogleUserAgent(pathname: string): "Google" | "OpenAuth" | null {
    if (
      pathname === MCP_PATH ||
      pathname === "/.well-known/oauth-protected-resource" ||
      pathname.startsWith("/.well-known/oauth-protected-resource/") ||
      pathname === "/.well-known/oauth-authorization-server"
    ) {
      return "Google";
    }
    if (pathname === "/oauth/register" || pathname === "/oauth/token") {
      return "OpenAuth";
    }
    return null;
  }

  function blockIngress(req: IncomingMessage, res: ServerResponse, pathname: string, reason: string): void {
    blockedCount += 1;
    const safePath = pathname.replace(/authorization/gi, "auth");
    logDebug("ingress.block", {
      reason,
      path: summarizeText(safePath, 120, config.token),
      ...extractRequestMeta(req, config.token),
    });
    sendStealthNotFound(res);
  }

  /**
   * 阶段 ①：公网/本机判定与入口门禁（置于 oauth.handle() 与 handleIconRequest() 之前）。
   * 返回 true 表示放行继续后续路由，返回 false 表示已写完响应。
   */
  function enforceIngressGate(req: IncomingMessage, res: ServerResponse, pathname: string): boolean {
    if (!isPublicRequest(req)) {
      return true;
    }

    if (pathname === HEALTH_PATH) {
      if (config.ingressMode === "any") {
        sendJson(res, 200, { ok: true });
        return false;
      }
      const providedProbe = headerString(req, "x-nexus-probe");
      if (providedProbe && safeEqual(providedProbe, probeSecret)) {
        sendJson(res, 200, { ok: true });
        return false;
      }
      blockIngress(req, res, pathname, "health_probe_missing");
      return false;
    }

    if (config.ingressMode === "any") {
      return true;
    }

    // 公网静态图标路径直接隐身 404，不污染入口门禁拦截计数
    if (isIconPath(pathname)) {
      sendStealthNotFound(res);
      return false;
    }

    // /oauth/authorize 交由阶段 ② 配对锁判定（开放态豁免 Google IP 与浏览器 Origin: null，锁定态回极简 404）
    if (pathname === "/oauth/authorize") {
      return true;
    }

    const expectedUa = requiredGoogleUserAgent(pathname);
    if (!expectedUa) {
      blockIngress(req, res, pathname, "path_not_allowed");
      return false;
    }

    const ua = headerString(req, "user-agent");
    if (ua !== expectedUa) {
      blockIngress(req, res, pathname, "ua_mismatch");
      return false;
    }

    const ip = extractClientIp(req);
    if (!googleCidr.matches(ip)) {
      blockIngress(req, res, pathname, "ip_not_google");
      return false;
    }

    return true;
  }

  /**
   * 阶段 ②：配对锁判定。锁定期间公网访问 /oauth/register 与 /oauth/authorize 一律回极简 404；
   * 本机直连不受限；已配对连接器的 /oauth/token 与 /mcp 不受影响。
   */
  function enforcePairingLock(req: IncomingMessage, res: ServerResponse, pathname: string): boolean {
    if (!isPublicRequest(req)) return true;
    if (pathname !== "/oauth/register" && pathname !== "/oauth/authorize") return true;
    if (oauth.isPairingOpen()) return true;

    logDebug("pairing.block", {
      path: summarizeText(pathname, 120, config.token),
      ...extractRequestMeta(req, config.token),
    });
    sendStealthNotFound(res);
    return false;
  }

  function allowedPublicHostnames(): Set<string> {
    const hosts = new Set<string>();
    for (const candidate of [config.tunnelUrl, config.tailscaleUrl, ...dynamicPublicUrls]) {
      const host = parseHostnameFromUrl(candidate);
      if (host) hosts.add(host);
    }
    return hosts;
  }

  /**
   * 阶段 ③：/mcp 的 Host 与 Origin 校验（无论是否配置静态 token 均执行）。
   * 允许回环主机与当前活跃公网隧道主机名；若带 Origin 头则必须与请求 Host 严格同源（含端口，拒绝 Origin: null 与跨站/跨端口 Origin）。
   */
  function enforceMcpHostAndOrigin(req: IncomingMessage, res: ServerResponse): boolean {
    const publicHosts = allowedPublicHostnames();
    const rawHost = headerString(req, "host");
    const hostParts = parseHostParts(rawHost);
    const isLoopbackHost = Boolean(rawHost && isLoopbackHostHeader(rawHost));
    const isPublicTunnelHost = Boolean(hostParts && publicHosts.has(hostParts.hostname));
    if (!hostParts || (!isLoopbackHost && !isPublicTunnelHost)) {
      logWarn("auth.deny", {
        status: 403,
        reason: "invalid_host",
        ...extractRequestMeta(req, config.token),
      });
      sendRpcError(res, 403, RPC_AUTH_FAILED, "拒绝非法 Host 头的请求。");
      return false;
    }

    if (req.headers.origin !== undefined) {
      const rawOrigin = headerString(req, "origin");
      let originOk = false;
      if (rawOrigin && rawOrigin.toLowerCase() !== "null") {
        try {
          const parsed = new URL(rawOrigin);
          if (parsed.origin === rawOrigin) {
            const originHostParts = parseHostParts(parsed.host);
            if (parsed.protocol === "http:" && isLoopbackHost && originHostParts) {
              const reqPort = hostParts.port || "80";
              const originPort = originHostParts.port || "80";
              originOk = originHostParts.hostname === hostParts.hostname && originPort === reqPort;
            } else if (parsed.protocol === "https:" && isPublicTunnelHost && originHostParts) {
              const reqPort = hostParts.port || "443";
              const originPort = originHostParts.port || "443";
              originOk = originHostParts.hostname === hostParts.hostname && originPort === reqPort;
            }
          }
        } catch {
          originOk = false;
        }
      }
      if (!originOk) {
        logWarn("auth.deny", {
          status: 403,
          reason: "invalid_origin",
          ...extractRequestMeta(req, config.token),
        });
        sendRpcError(res, 403, RPC_AUTH_FAILED, "拒绝非法 Origin 头的请求。");
        return false;
      }
    }
    return true;
  }

  function sendBruteLocked(req: IncomingMessage, res: ServerResponse): void {
    logWarn("auth.brute_lock", {
      status: 429,
      ...extractRequestMeta(req, config.token),
    });
    sendRpcError(res, 429, RPC_AUTH_FAILED, "错误令牌尝试过于频繁，请稍后再试。");
  }

  function isInvalidTokenLocked(ip: string, now: number): boolean {
    const until = invalidTokenLockedUntil.get(ip);
    if (until === undefined) return false;
    if (now >= until) {
      invalidTokenLockedUntil.delete(ip);
      return false;
    }
    return true;
  }

  /** 记录一次 invalid_token 失败；若 1 分钟内超过 10 次则锁定 5 分钟并返回 true */
  function recordInvalidTokenFailure(ip: string, now: number): boolean {
    const cutoff = now - INVALID_TOKEN_WINDOW_MS;
    const recent = (invalidTokenHits.get(ip) ?? []).filter((ts) => ts > cutoff);
    recent.push(now);
    if (recent.length > INVALID_TOKEN_LIMIT) {
      invalidTokenHits.delete(ip);
      invalidTokenLockedUntil.set(ip, now + INVALID_TOKEN_LOCK_MS);
      return true;
    }
    invalidTokenHits.set(ip, recent);
    return false;
  }

  async function route(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const requestUrl = new URL(req.url ?? "/", "http://localhost");
    if (requestUrl.pathname !== HEALTH_PATH && requestUrl.pathname !== "/favicon.ico") {
      res.once("finish", () => {
        logDebug(
          "http.req",
          extractDebugRequestMeta(req, requestUrl.pathname, res.statusCode, config.token),
        );
      });
    }

    // ① 公网/本机判定与入口门禁（置于 oauth.handle() 与 handleIconRequest() 之前）
    if (!enforceIngressGate(req, res, requestUrl.pathname)) {
      return;
    }

    // ② 配对锁判定
    if (!enforcePairingLock(req, res, requestUrl.pathname)) {
      return;
    }

    // OAuth 元数据 / 注册 / 授权 / 令牌端点先于 MCP 端点处理
    if (await oauth.handle(req, res, requestUrl.pathname, requestUrl)) {
      return;
    }

    // 本机直连健康检查：暴露服务存活与非敏感运行指纹，不带任何凭据（公网已在入口门禁处理）
    if (requestUrl.pathname === HEALTH_PATH) {
      sendJson(res, 200, { ok: true, service: "nexus-mcp", ...getRuntimeIdentity() });
      return;
    }

    // 静态图标在鉴权之前：供云端连接器与浏览器抓取 /favicon.ico 等路径，不刷日志
    if (handleIconRequest(req, res, requestUrl.pathname)) {
      return;
    }

    if (requestUrl.pathname !== MCP_PATH) {
      sendStealthNotFound(res);
      return;
    }

    // ③ /mcp 的 Host / Origin 校验（位于入口门禁与配对锁之后、鉴权之前）
    if (!enforceMcpHostAndOrigin(req, res)) {
      return;
    }

    // 兼容 Gemini 后端清理会话时发无凭据 DELETE /mcp：仅在未带 Authorization 头且携带已存在的真实
    // 122-bit 随机 Mcp-Session-Id 时立即释放对应会话；未知 sid 或错误令牌仍走下方鉴权返回 401。
    if (
      config.token &&
      (req.method ?? "GET").toUpperCase() === "DELETE" &&
      !headerString(req, "authorization")
    ) {
      const sid = sessionIdOf(req);
      if (sid) {
        const active = sessions.get(sid);
        if (active) {
          await releaseSession(active, sessions, "client", forgetSession);
          res.writeHead(200, SECURITY_HEADERS);
          res.end();
          return;
        }
        if (hasValidPersistedSession(sid)) {
          forgetSession(sid);
          res.writeHead(200, SECURITY_HEADERS);
          res.end();
          return;
        }
      }
    }

    // ④ 鉴权与 invalid_token 独立防爆破锁（仅在携带非空 Authorization 头时检查锁定，不误伤无凭据发现探测）
    const clientIpKey = extractClientIp(req) ?? "unknown";
    const now = Date.now();
    if (config.token && Boolean(headerString(req, "authorization")) && isInvalidTokenLocked(clientIpKey, now)) {
      sendBruteLocked(req, res);
      return;
    }

    const auth = checkAuth(req, config, oauth);
    if (auth) {
      if (auth.reason === "invalid_token" && recordInvalidTokenFailure(clientIpKey, now)) {
        sendBruteLocked(req, res);
        return;
      }
      const reqMethod = (req.method ?? "GET").toUpperCase();
      const isExpectedUnauthProbe =
        (reqMethod === "HEAD" || reqMethod === "DELETE") && auth.reason === "missing_credentials";
      const authLogFields = {
        status: auth.status,
        reason: auth.reason,
        ...extractRequestMeta(req, config.token),
      };
      if (isExpectedUnauthProbe) {
        logDebug("auth.deny", authLogFields);
      } else {
        logWarn("auth.deny", authLogFields);
      }
      const headers: Record<string, string> = {};
      if (auth.status === 401) headers["WWW-Authenticate"] = oauth.wwwAuthenticate(auth.oauthError);
      sendRpcError(res, auth.status, RPC_AUTH_FAILED, auth.message, headers);
      return;
    }

    const method = req.method ?? "GET";
    if (method !== "POST" && method !== "GET" && method !== "DELETE") {
      sendRpcError(res, 405, RPC_INVALID_REQUEST, `MCP 端点不接受 ${method}`, {
        Allow: "GET, POST, DELETE",
      });
      return;
    }

    const sessionId = sessionIdOf(req);

    if (method === "POST") {
      let raw: string;
      try {
        raw = await readBody(req, MAX_BODY_BYTES);
      } catch (error) {
        sendRpcError(res, 413, RPC_INVALID_REQUEST, (error as Error).message);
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
        const existing = sessions.get(sessionId);
        if (!existing) {
          if (hasInitializeMessage(parsed)) {
            // 客户端带着旧/已失效的 Mcp-Session-Id 重试 initialize 时忽略旧头，直接签发新会话
            delete req.headers[SESSION_HEADER];
          } else if (hasValidPersistedSession(sessionId)) {
            await handleResumedPost(req, res, parsed, sessionId);
            return;
          } else {
            sendSessionNotFound(res, sessionId, method);
            return;
          }
        } else {
          existing.lastSeen = Date.now();
          touchPersistedSession(sessionId, existing.lastSeen);
          for (const rpcMethod of rpcControlMethods(parsed)) {
            logDebug("mcp.rpc", { sid: sessionId.slice(0, 8), method: rpcMethod });
          }
          await existing.transport.handleRequest(req, res, parsed);
          return;
        }
      }

      if (!hasInitializeMessage(parsed)) {
        sendRpcError(res, 400, RPC_INVALID_REQUEST, `缺少 ${SESSION_HEADER} 头，只有 initialize 请求可以不带头。`);
        return;
      }

      for (const rpcMethod of rpcControlMethods(parsed)) {
        logDebug("mcp.rpc", { sid: "init", method: rpcMethod });
      }
      const session = createSession(
        config,
        sessions,
        publicBaseUrl(),
        rememberSession,
        forgetSession,
      );
      await session.server.connect(session.transport);
      await session.transport.handleRequest(req, res, parsed);
      if (session.id) {
        logInfo("session.open", { sid: session.id.slice(0, 8), active: sessions.size });
      } else {
        // initialize 没走完（客户端中断或协议错误），别把孤儿实例留在表外
        await releaseSession(session, sessions, "init_failed", forgetSession);
      }
      return;
    }

    if (!sessionId) {
      sendRpcError(res, 400, RPC_INVALID_REQUEST, `缺少 ${SESSION_HEADER} 头。`);
      return;
    }
    const existing = sessions.get(sessionId);
    if (!existing) {
      if (method === "DELETE" && hasValidPersistedSession(sessionId)) {
        forgetSession(sessionId);
        res.writeHead(200, SECURITY_HEADERS);
        res.end();
        return;
      }
      if (method === "GET" && hasValidPersistedSession(sessionId)) {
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
    existing.lastSeen = Date.now();
    if (method === "GET") {
      const sidShort = sessionId.slice(0, 8);
      logDebug("sse.open", { sid: sidShort });
      res.once("close", () => {
        logDebug("sse.close", { sid: sidShort });
      });
    }
    await existing.transport.handleRequest(req, res);
  }

  async function start(): Promise<void> {
    if (listener) return;

    const server = http.createServer((req, res) => {
      route(req, res).catch((error: unknown) => {
        const message = error instanceof Error ? error.message : String(error);
        logError("service.error", { err: safeText(message) });
        if (res.headersSent) {
          res.end();
          return;
        }
        sendRpcError(res, 500, RPC_INTERNAL_ERROR, `服务内部错误: ${safeText(message)}`);
      });
    });

    await new Promise<void>((resolve, reject) => {
      const onError = (error: Error) => reject(error);
      server.once("error", onError);
      server.listen(config.port, LISTEN_HOST, () => {
        server.off("error", onError);
        resolve();
      });
    });

    listener = server;
    const address = server.address();
    actualPort = typeof address === "object" && address ? address.port : config.port;
    ready = true;
    googleCidr.startBackgroundRefresh();
    sweeper = setInterval(() => sweepIdleSessions(), SESSION_SWEEP_MS);
    sweeper.unref();
    logInfo("service.start", {
      url: url(),
      auth: config.token ? "bearer+oauth" : "loopback_only",
    });
  }

  async function stop(options?: { preserveSessions?: boolean }): Promise<void> {
    const preserveSessions = options?.preserveSessions === true;
    const current = listener;
    listener = undefined;
    ready = false;
    googleCidr.stop();
    if (sweeper) {
      clearInterval(sweeper);
      sweeper = undefined;
    }

    if (current) {
      await new Promise<void>((resolve) => {
        current.close(() => resolve());
        current.closeAllConnections();
      });
    }

    for (const session of [...sessions.values()]) {
      await releaseSession(session, sessions, "shutdown");
    }
    sessions.clear();
    if (!preserveSessions) {
      persistedSessions.clear();
      lastPersistedAt.clear();
      resumedLogged.clear();
    }
    persistSessionsNow();
    await closeExecutor();

    if (current) logInfo("service.stop", { url: url() });
  }

  async function revokeAllAuth(): Promise<RevokeAllResult & { closedSessions: number }> {
    const oauthResult = oauth.revokeAll();
    const activeSessions = [...sessions.values()];
    for (const session of activeSessions) {
      await releaseSession(session, sessions, "client", forgetSession);
    }
    sessions.clear();
    persistedSessions.clear();
    lastPersistedAt.clear();
    resumedLogged.clear();
    persistSessionsNow();
    const result = { ...oauthResult, closedSessions: activeSessions.length };
    logWarn("oauth.revoke_all", result);
    return result;
  }

  return {
    start,
    stop,
    isRunning: () => ready,
    port: () => actualPort,
    url,
    sessionCount: () => sessions.size,
    oauthInfo: () => ({ available: oauth.oauthEnabled(), url: oauth.authorizeUrl() }),
    probeToken: () => probeSecret,
    ingressBlockedCount: () => blockedCount,
    pairingStatus: () => oauth.pairingStatus(),
    openPairingWindow: (durationMs?: number) => oauth.openPairingWindow(durationMs),
    lockPairing: () => oauth.lockPairing(),
    revokeAllAuth,
    setDynamicPublicUrls: (urls: string[]) => {
      dynamicPublicUrls = urls.filter((u) => typeof u === "string" && u.trim() !== "");
    },
  };
}
