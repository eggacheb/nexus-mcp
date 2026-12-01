import { randomBytes } from "node:crypto";
import type { IncomingMessage, ServerResponse } from "node:http";
import type { AppConfig } from "./config.js";
import {
  ensureHttpUrl,
  extractClientIp,
  hasProxyForwardingHeaders,
  headerString,
  isLoopbackAddress,
  isPublicRequest,
  redactLogField,
  sendJson,
  sendRpcError,
  sendStealthNotFound,
} from "./httpHelpers.js";
import { isIconPath } from "./icon.js";
import { logDebug, logWarn } from "./log.js";
import type { LogFieldValue } from "./log.js";
import { isMediaLinkPath } from "./mediaLinks.js";
import { safeEqual } from "./oauth.js";

const MCP_PATH = "/mcp";
const HEALTH_PATH = "/health";
export const PROBE_HEADER_NAME = "x-nexus-probe";

/** /mcp 错误凭据（invalid_token）按 IP 独立滑动窗口防爆破锁定：每分钟超 10 次锁 5 分钟 */
const INVALID_TOKEN_WINDOW_MS = 60_000;
const INVALID_TOKEN_LIMIT = 10;
const INVALID_TOKEN_LOCK_MS = 5 * 60 * 1000;
const MAX_TRACKED_AUTH_IPS = 1_000;

function pruneBoundedMap<V>(map: Map<string, V>, maxSize: number, isExpired: (value: V) => boolean): void {
  if (map.size < maxSize) return;
  for (const [key, value] of map) {
    if (isExpired(value)) map.delete(key);
  }
  while (map.size >= maxSize) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
}

/** JSON-RPC 鉴权失败错误码 */
export const RPC_AUTH_FAILED = -32001;

export interface GoogleCidrLike {
  matches(ip: string | undefined): boolean;
  startBackgroundRefresh(): void;
  stop(): void;
}

export interface IngressGuardOptions {
  config: AppConfig;
  googleCidr: GoogleCidrLike;
  isPairingOpen: () => boolean;
  validateAccessToken: (token: string) => boolean;
  wwwAuthenticate: (oauthError?: string) => string;
  now?: () => number;
  probeSecret?: string;
}

interface AuthFailure {
  status: number;
  reason: string;
  message: string;
  /** 令牌无效时带给 WWW-Authenticate 的 OAuth 错误码（RFC 6750） */
  oauthError?: string;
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
    return new URL(ensureHttpUrl(trimmed)).hostname.toLowerCase() || null;
  } catch {
    return null;
  }
}

function isLoopbackHostname(hostname: string): boolean {
  if (hostname === "::1" || hostname === "localhost") return true;
  if (/^127(?:\.\d{1,3}){3}$/.test(hostname)) {
    return hostname.split(".").every((octet) => Number(octet) <= 255);
  }
  return false;
}

/**
 * 校验 Host 请求头是否指向本机回环地址，防止 token 为空时被 DNS Rebinding
 * 或不带转发头的原始 TCP 隧道（如 ssh -R / frp tcp）绕过本机直连限制。
 */
function isLoopbackHostHeader(hostHeader: string | undefined): boolean {
  const parts = parseHostParts(hostHeader);
  return parts ? isLoopbackHostname(parts.hostname) : false;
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

/** 脱敏提取请求来源元数据，严禁包含任何凭据或 "authorization" 字样 */
export function extractRequestMeta(req: IncomingMessage, secret: string): Record<string, LogFieldValue> {
  const ua = headerString(req, "user-agent");
  const origin = headerString(req, "origin");
  const host = headerString(req, "host");
  const ip = extractClientIp(req);
  const country = headerString(req, "cf-ipcountry");
  const ray = headerString(req, "cf-ray");
  return {
    method: req.method ?? "GET",
    ip: ip ? redactLogField(ip, secret, 64) : undefined,
    country: country ? redactLogField(country, secret, 16) : undefined,
    host: host ? redactLogField(host, secret, 80) : undefined,
    origin: origin ? redactLogField(origin, secret, 100) : undefined,
    ua: ua ? redactLogField(ua, secret, 120) : undefined,
    ray: ray ? redactLogField(ray, secret, 64) : undefined,
  };
}

export class IngressGuard {
  private readonly config: AppConfig;
  private readonly googleCidr: GoogleCidrLike;
  private readonly isPairingOpen: () => boolean;
  private readonly validateAccessToken: (token: string) => boolean;
  private readonly wwwAuthenticate: (oauthError?: string) => string;
  private readonly now: () => number;
  private readonly probeSecret: string;

  private blocked = 0;
  private dynamicPublicUrls: string[] = [];
  private readonly invalidTokenHits = new Map<string, number[]>();
  private readonly invalidTokenLockedUntil = new Map<string, number>();

  constructor(options: IngressGuardOptions) {
    this.config = options.config;
    this.googleCidr = options.googleCidr;
    this.isPairingOpen = options.isPairingOpen;
    this.validateAccessToken = options.validateAccessToken;
    this.wwwAuthenticate = options.wwwAuthenticate;
    this.now = options.now ?? Date.now;
    this.probeSecret = options.probeSecret ?? randomBytes(24).toString("base64url");
  }

  start(): void {
    this.googleCidr.startBackgroundRefresh();
  }

  stop(): void {
    this.googleCidr.stop();
  }

  probeToken(): string {
    return this.probeSecret;
  }

  blockedCount(): number {
    return this.blocked;
  }

  matchesGoogleCidr(ip: string | undefined): boolean {
    return this.googleCidr.matches(ip);
  }

  setDynamicPublicUrls(urls: string[]): void {
    this.dynamicPublicUrls = urls.filter((u) => typeof u === "string" && u.trim() !== "");
  }

  /**
   * 阶段 ①：公网/本机判定与入口门禁（置于 oauth.handle() 与 handleIconRequest() 之前）。
   * 返回 true 表示放行继续后续路由，返回 false 表示已写完响应。
   */
  enforceIngressGate(req: IncomingMessage, res: ServerResponse, pathname: string): boolean {
    if (!isPublicRequest(req)) {
      return true;
    }

    if (pathname === HEALTH_PATH) {
      if (this.config.ingressMode === "any") {
        sendJson(res, 200, { ok: true });
        return false;
      }
      const providedProbe = headerString(req, PROBE_HEADER_NAME);
      if (providedProbe && safeEqual(providedProbe, this.probeSecret)) {
        sendJson(res, 200, { ok: true });
        return false;
      }
      this.blockIngress(req, res, pathname, "health_probe_missing");
      return false;
    }

    if (this.config.ingressMode === "any") {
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

    // 临时媒体链：仅匹配合法单段 /media/<token>。
    // 2026-12-01 经 Cloudflare 命名隧道实机拉取位图与 35.2 MiB PDF 核实，云端远程计算机出口 IP
    // 落在 Google 官方 goog.json CIDR 列表之外（google_cidr=false），因此 google 模式按 ADR-0016
    // 固化为「Google-Agent UA + 256-bit 一次性短时令牌 + 隐身 404」，不叠加 Google IP 拦截。
    if (isMediaLinkPath(pathname)) {
      const ua = headerString(req, "user-agent");
      if (!ua || !ua.includes("Google-Agent")) {
        this.blockIngress(req, res, pathname, "ua_mismatch");
        return false;
      }
      return true;
    }

    const expectedUa = requiredGoogleUserAgent(pathname);
    if (!expectedUa) {
      this.blockIngress(req, res, pathname, "path_not_allowed");
      return false;
    }

    const ua = headerString(req, "user-agent");
    if (ua !== expectedUa) {
      this.blockIngress(req, res, pathname, "ua_mismatch");
      return false;
    }

    const ip = extractClientIp(req);
    if (!this.googleCidr.matches(ip)) {
      this.blockIngress(req, res, pathname, "ip_not_google");
      return false;
    }

    return true;
  }

  /**
   * 阶段 ②：配对锁判定。锁定期间公网访问 /oauth/register 与 /oauth/authorize 一律回极简 404；
   * 本机直连不受限；已配对连接器的 /oauth/token 与 /mcp 不受影响。
   */
  enforcePairingLock(req: IncomingMessage, res: ServerResponse, pathname: string): boolean {
    if (!isPublicRequest(req)) return true;
    if (pathname !== "/oauth/register" && pathname !== "/oauth/authorize") return true;
    if (this.isPairingOpen()) return true;

    logDebug("pairing.block", {
      path: redactLogField(pathname, this.config.token),
      ...extractRequestMeta(req, this.config.token),
    });
    sendStealthNotFound(res);
    return false;
  }

  /**
   * 阶段 ③：/mcp 的 Host 与 Origin 校验（无论是否配置静态 token 均执行）。
   * 允许回环主机与当前活跃公网隧道主机名；若带 Origin 头则必须与请求 Host 严格同源（含端口，拒绝 Origin: null 与跨站/跨端口 Origin）。
   */
  enforceMcpHostAndOrigin(req: IncomingMessage, res: ServerResponse): boolean {
    const publicHosts = this.allowedPublicHostnames();
    const rawHost = headerString(req, "host");
    const hostParts = parseHostParts(rawHost);
    const isLoopbackHost = Boolean(hostParts && isLoopbackHostname(hostParts.hostname));
    const isPublicTunnelHost = Boolean(hostParts && publicHosts.has(hostParts.hostname));
    if (!hostParts || (!isLoopbackHost && !isPublicTunnelHost)) {
      this.denyMcpAuth(req, res, "invalid_host", "拒绝非法 Host 头的请求。");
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
            const defaultPort =
              parsed.protocol === "http:" && isLoopbackHost
                ? "80"
                : parsed.protocol === "https:" && isPublicTunnelHost
                  ? "443"
                  : null;
            if (defaultPort && originHostParts) {
              const reqPort = hostParts.port || defaultPort;
              const originPort = originHostParts.port || defaultPort;
              originOk = originHostParts.hostname === hostParts.hostname && originPort === reqPort;
            }
          }
        } catch {
          originOk = false;
        }
      }
      if (!originOk) {
        this.denyMcpAuth(req, res, "invalid_origin", "拒绝非法 Origin 头的请求。");
        return false;
      }
    }
    return true;
  }

  private denyMcpAuth(req: IncomingMessage, res: ServerResponse, reason: string, message: string): void {
    logWarn("auth.deny", {
      status: 403,
      reason,
      ...extractRequestMeta(req, this.config.token),
    });
    sendRpcError(res, 403, RPC_AUTH_FAILED, message);
  }

  /**
   * 阶段 ④：鉴权与 invalid_token 独立防爆破锁（仅在携带非空 Authorization 头时检查锁定，不误伤无凭据发现探测）。
   * 返回 true 表示鉴权通过，返回 false 表示已写完 401/403/429 响应。
   */
  enforceAuth(req: IncomingMessage, res: ServerResponse): boolean {
    const clientIpKey = extractClientIp(req) ?? "unknown";
    const now = this.now();
    if (
      this.config.token &&
      Boolean(headerString(req, "authorization")) &&
      this.isInvalidTokenLocked(clientIpKey, now)
    ) {
      this.sendBruteLocked(req, res);
      return false;
    }

    const auth = this.checkAuth(req);
    if (!auth) {
      return true;
    }

    if (auth.reason === "invalid_token" && this.recordInvalidTokenFailure(clientIpKey, now)) {
      this.sendBruteLocked(req, res);
      return false;
    }
    const reqMethod = (req.method ?? "GET").toUpperCase();
    const isExpectedUnauthProbe =
      (reqMethod === "HEAD" || reqMethod === "DELETE") && auth.reason === "missing_credentials";
    const authLogFields = {
      status: auth.status,
      reason: auth.reason,
      ...extractRequestMeta(req, this.config.token),
    };
    if (isExpectedUnauthProbe) {
      logDebug("auth.deny", authLogFields);
    } else {
      logWarn("auth.deny", authLogFields);
    }
    const headers: Record<string, string> = {};
    if (auth.status === 401) headers["WWW-Authenticate"] = this.wwwAuthenticate(auth.oauthError);
    sendRpcError(res, auth.status, RPC_AUTH_FAILED, auth.message, headers);
    return false;
  }

  private blockIngress(req: IncomingMessage, res: ServerResponse, pathname: string, reason: string): void {
    this.blocked += 1;
    logDebug("ingress.block", {
      reason,
      path: redactLogField(pathname, this.config.token),
      ...extractRequestMeta(req, this.config.token),
    });
    sendStealthNotFound(res);
  }

  private allowedPublicHostnames(): Set<string> {
    const hosts = new Set<string>();
    for (const candidate of [this.config.tunnelUrl, this.config.tailscaleUrl, ...this.dynamicPublicUrls]) {
      const host = parseHostnameFromUrl(candidate);
      if (host) hosts.add(host);
    }
    return hosts;
  }

  private checkAuth(req: IncomingMessage): AuthFailure | null {
    const remote = req.socket.remoteAddress;

    if (!this.config.token) {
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

    const header = headerString(req, "authorization");
    if (!header) {
      return { status: 401, reason: "missing_credentials", message: "缺少 Authorization 请求头，需要 Bearer 令牌。" };
    }
    const parts = header.split(/\s+/);
    const [scheme, value] = parts;
    if (parts.length !== 2 || !scheme || scheme.toLowerCase() !== "bearer" || !value) {
      return { status: 401, reason: "invalid_scheme", message: "Authorization 头格式不对，需要写成 Bearer <令牌>。" };
    }
    if (safeEqual(value, this.config.token)) {
      return null;
    }
    // 静态令牌不匹配时再试 OAuth 访问令牌，两条鉴权路并存
    if (this.validateAccessToken(value)) {
      return null;
    }
    return {
      status: 401,
      reason: "invalid_token",
      message: "令牌不正确：既不是静态 Bearer 令牌，也不是有效的 OAuth 访问令牌。",
      oauthError: "invalid_token",
    };
  }

  private sendBruteLocked(req: IncomingMessage, res: ServerResponse): void {
    logWarn("auth.brute_lock", {
      status: 429,
      ...extractRequestMeta(req, this.config.token),
    });
    sendRpcError(res, 429, RPC_AUTH_FAILED, "错误令牌尝试过于频繁，请稍后再试。");
  }

  private isInvalidTokenLocked(ip: string, now: number): boolean {
    const until = this.invalidTokenLockedUntil.get(ip);
    if (until === undefined) return false;
    if (now >= until) {
      this.invalidTokenLockedUntil.delete(ip);
      return false;
    }
    return true;
  }

  /** 记录一次 invalid_token 失败；若 1 分钟内超过 10 次则锁定 5 分钟并返回 true */
  private recordInvalidTokenFailure(ip: string, now: number): boolean {
    const cutoff = now - INVALID_TOKEN_WINDOW_MS;
    const recent = (this.invalidTokenHits.get(ip) ?? []).filter((ts) => ts > cutoff);
    this.invalidTokenHits.delete(ip);
    recent.push(now);
    if (recent.length > INVALID_TOKEN_LIMIT) {
      if (!this.invalidTokenLockedUntil.has(ip)) {
        pruneBoundedMap(this.invalidTokenLockedUntil, MAX_TRACKED_AUTH_IPS, (until) => now >= until);
      }
      this.invalidTokenLockedUntil.delete(ip);
      this.invalidTokenLockedUntil.set(ip, now + INVALID_TOKEN_LOCK_MS);
      return true;
    }
    pruneBoundedMap(this.invalidTokenHits, MAX_TRACKED_AUTH_IPS, (hits) => {
      const lastHit = hits.at(-1);
      return lastHit === undefined || lastHit <= cutoff;
    });
    this.invalidTokenHits.set(ip, recent);
    return false;
  }
}
