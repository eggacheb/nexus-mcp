import http from "node:http";
import type { IncomingMessage, Server, ServerResponse } from "node:http";
import path from "node:path";
import type { AppConfig } from "./config.js";
import { configFilePath } from "./config.js";
import { closeExecutor, getExecutor } from "./executor.js";
import { GoogleCidrMatcher } from "./googleCidr.js";
import {
  ensureHttpUrl,
  errorMessage,
  extractClientIp,
  headerString,
  redactLogField,
  SECURITY_HEADERS,
  sendJson,
  sendRpcError,
  sendStealthNotFound,
} from "./httpHelpers.js";
import { handleIconRequest } from "./icon.js";
import { extractRequestMeta, IngressGuard, PROBE_HEADER_NAME } from "./ingressGuard.js";
import { logDebug, logError, logInfo, logWarn, redactText, summarizeText } from "./log.js";
import type { LogFieldValue } from "./log.js";
import { MediaLinkStore, parseMediaLinkToken } from "./mediaLinks.js";
import type { IssueMediaLinkInput } from "./mediaLinks.js";
import { OAuthProvider } from "./oauth.js";
import type { PairingStatus, RevokeAllResult } from "./oauth.js";
import { sessionIdOf, SessionRegistry } from "./sessionRegistry.js";
import { getRuntimeIdentity } from "./status.js";

const MCP_PATH = "/mcp";
/** 健康检查：无鉴权，面板可达性探测与排障（公网/本地）都打这里 */
const HEALTH_PATH = "/health";
const LISTEN_HOST = "127.0.0.1";
const RPC_INTERNAL_ERROR = -32603;

export interface McpService {
  start(): Promise<void>;
  stop(): Promise<void>;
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
  /** 同步当前活跃动态公网 URL（临时隧道 / 动态 Tailscale），供 /mcp Host/Origin 校验使用 */
  setDynamicPublicUrls(urls: string[]): void;
  /** 绑定单一活跃公网地址提供器（供临时媒体链实时签发使用，与 Host 白名单集合解耦） */
  setActivePublicUrlProvider(provider: () => string | undefined): void;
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
  const hdrs = Object.keys(req.headers)
    .filter((k) => k.toLowerCase() !== PROBE_HEADER_NAME)
    .map((k) => (k.toLowerCase().includes("authorization") ? "auth-hdr" : k.toLowerCase()))
    .sort()
    .join(",");
  const sid = sessionIdOf(req);
  const accept = headerString(req, "accept");
  const ctype = headerString(req, "content-type");
  return {
    ...extractRequestMeta(req, secret),
    path: redactLogField(pathname, secret),
    status,
    cred,
    sid: sid ? sid.slice(0, 8) : undefined,
    accept: accept ? redactLogField(accept, secret, 80) : undefined,
    ctype: ctype ? redactLogField(ctype, secret, 60) : undefined,
    hdrs: hdrs ? summarizeText(hdrs, 200, secret) : undefined,
  };
}

export function createMcpService(config: AppConfig): McpService {
  let listener: Server | undefined;
  let actualPort = config.port;
  let ready = false;
  let activePublicUrlProvider: (() => string | undefined) | undefined;
  const mediaLinks = new MediaLinkStore();

  /** 对外公布的 base：配了隧道用隧道地址，否则本机地址；OAuth 元数据与授权入口都从这里拼 */
  function publicBaseUrl(): string {
    const tunnel = config.tunnelUrl?.trim();
    if (tunnel) {
      return ensureHttpUrl(tunnel).replace(/\/+$/, "");
    }
    return `http://127.0.0.1:${actualPort}`;
  }

  /** 单一活跃公网 origin：经 provider 实时拉取（未绑定时回退 config.tunnelUrl），归一为纯 origin */
  function activePublicOrigin(): string | undefined {
    const raw = activePublicUrlProvider ? activePublicUrlProvider() : config.tunnelUrl;
    const trimmed = raw?.trim();
    if (!trimmed) return undefined;
    try {
      return new URL(ensureHttpUrl(trimmed)).origin;
    } catch {
      return undefined;
    }
  }

  function issueMediaLink(input: IssueMediaLinkInput): { url: string; expiresAt: number } | null {
    const origin = activePublicOrigin();
    if (!origin) return null;
    const { token, expiresAt } = mediaLinks.issue(input);
    return { url: `${origin}/media/${token}`, expiresAt };
  }

  // OAuth 与活跃会话索引均与 config.json 放同一目录，热切换重启后可透明恢复未关闭的历史会话
  const configDir = path.dirname(configFilePath());
  const oauthStorePath = path.join(configDir, "oauth-store.json");
  const sessionsStorePath = path.join(configDir, "sessions-store.json");

  const oauth = new OAuthProvider({
    approvalSecret: () => config.token,
    publicBaseUrl,
    storePath: oauthStorePath,
  });

  const guard = new IngressGuard({
    config,
    googleCidr: new GoogleCidrMatcher({
      cachePath: path.join(configDir, "google-cidr-cache.json"),
      sourceUrl: process.env.NEXUS_GOOGLE_CIDR_URL?.trim() || undefined,
    }),
    isPairingOpen: () => oauth.isPairingOpen(),
    validateAccessToken: (token) => oauth.validateAccessToken(token),
    wwwAuthenticate: (oauthError) => oauth.wwwAuthenticate(oauthError),
  });

  const sessions = new SessionRegistry({
    config,
    storePath: sessionsStorePath,
    publicBaseUrl,
    issueMediaLink,
  });

  /** 临时媒体链下载路由：方法校验先于消费、局部异常隐身兜底、大文件放宽超时、严守 ADR-0001 经执行层取字节 */
  async function handleMediaRequest(req: IncomingMessage, res: ServerResponse, token: string): Promise<void> {
    try {
      if ((req.method ?? "GET").toUpperCase() !== "GET") {
        sendStealthNotFound(res);
        return;
      }
      const record = mediaLinks.consume(token);
      if (!record) {
        sendStealthNotFound(res);
        return;
      }
      req.setTimeout(0);
      res.setTimeout(0);
      const result = await getExecutor().readMediaBytes({
        root: config.root,
        path: record.targetPath,
      });
      if (res.destroyed || res.writableEnded) {
        return;
      }
      const body = Buffer.from(result.data, "base64");
      res.writeHead(200, {
        ...SECURITY_HEADERS,
        "Content-Type": result.mime_type,
        "Content-Length": body.length,
        Connection: "close",
      });
      res.end(body);
      const clientIp = extractClientIp(req);
      logInfo("media.served", {
        path: "/media/***",
        mime: result.mime_type,
        bytes: body.length,
        ip: clientIp ? redactLogField(clientIp, config.token, 64) : undefined,
        google_cidr: guard.matchesGoogleCidr(clientIp),
      });
    } catch (error) {
      logWarn("media.serve_failed", {
        path: "/media/***",
        err: redactLogField(errorMessage(error), config.token, 160),
      });
      if (!res.headersSent) {
        sendStealthNotFound(res);
      } else {
        res.destroy();
      }
    }
  }

  function url(): string {
    return `http://${LISTEN_HOST}:${actualPort}${MCP_PATH}`;
  }

  /** 任何要写日志或回给客户端的动态文本都先过这道，防止令牌从查询串之类的地方漏出去 */
  function safeText(message: string): string {
    return redactText(message, config.token);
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

    // ① 入口门禁（置于 oauth.handle() 与 handleIconRequest() 之前）
    if (!guard.enforceIngressGate(req, res, requestUrl.pathname)) {
      return;
    }

    // ② 配对锁判定
    if (!guard.enforcePairingLock(req, res, requestUrl.pathname)) {
      return;
    }

    // ③ OAuth 元数据 / 注册 / 授权 / 令牌端点先于 MCP 端点处理
    if (await oauth.handle(req, res, requestUrl.pathname, requestUrl)) {
      return;
    }

    // ④ 本机直连健康检查（公网已在入口门禁处理）
    if (requestUrl.pathname === HEALTH_PATH) {
      sendJson(res, 200, { ok: true, service: "nexus-mcp", ...getRuntimeIdentity() });
      return;
    }

    // ⑤ 静态图标在鉴权之前：供云端连接器与浏览器抓取 /favicon.ico 等路径，不刷日志
    if (handleIconRequest(req, res, requestUrl.pathname)) {
      return;
    }

    // ⑤b 临时媒体链下载：由阶段 ① 入口门禁 + 256-bit 一次性短时令牌双重保护
    const mediaToken = parseMediaLinkToken(requestUrl.pathname);
    if (mediaToken !== null) {
      await handleMediaRequest(req, res, mediaToken);
      return;
    }

    if (requestUrl.pathname !== MCP_PATH) {
      sendStealthNotFound(res);
      return;
    }

    // ⑥ /mcp 的 Host / Origin 校验
    if (!guard.enforceMcpHostAndOrigin(req, res)) {
      return;
    }

    // ⑦ 无凭据已知 sid 的 DELETE /mcp 兼容（未知 sid 或错令牌仍落入下步 401）
    if (await sessions.tryUnauthenticatedDelete(req, res)) {
      return;
    }

    // ⑧ 鉴权与 invalid_token 独立防爆破锁
    if (!guard.enforceAuth(req, res)) {
      return;
    }

    await sessions.handleMcpRequest(req, res);
  }

  async function start(): Promise<void> {
    if (listener) return;

    const server = http.createServer((req, res) => {
      route(req, res).catch((error: unknown) => {
        const message = errorMessage(error);
        logError("service.error", { err: redactLogField(message, config.token, 200) });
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
    guard.start();
    sessions.start();
    logInfo("service.start", {
      url: url(),
      auth: config.token ? "bearer+oauth" : "loopback_only",
    });
  }

  async function stop(): Promise<void> {
    const current = listener;
    listener = undefined;
    ready = false;
    mediaLinks.clear();
    guard.stop();

    if (current) {
      await new Promise<void>((resolve) => {
        current.close(() => resolve());
        current.closeAllConnections();
      });
    }

    await sessions.stop();
    await closeExecutor();

    if (current) logInfo("service.stop", { url: url() });
  }

  async function revokeAllAuth(): Promise<RevokeAllResult & { closedSessions: number }> {
    mediaLinks.clear();
    const oauthResult = oauth.revokeAll();
    const closedSessions = await sessions.revokeAll();
    const result = { ...oauthResult, closedSessions };
    logWarn("oauth.revoke_all", result);
    return result;
  }

  return {
    start,
    stop,
    isRunning: () => ready,
    port: () => actualPort,
    url,
    sessionCount: () => sessions.count(),
    oauthInfo: () => ({ available: oauth.oauthEnabled(), url: oauth.authorizeUrl() }),
    probeToken: () => guard.probeToken(),
    ingressBlockedCount: () => guard.blockedCount(),
    pairingStatus: () => oauth.pairingStatus(),
    openPairingWindow: (durationMs?: number) => oauth.openPairingWindow(durationMs),
    lockPairing: () => oauth.lockPairing(),
    revokeAllAuth,
    setDynamicPublicUrls: (urls: string[]) => guard.setDynamicPublicUrls(urls),
    setActivePublicUrlProvider: (provider: () => string | undefined) => {
      activePublicUrlProvider = provider;
    },
  };
}
