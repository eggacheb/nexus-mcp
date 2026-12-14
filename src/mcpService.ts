import http from "node:http";
import type { IncomingMessage, Server, ServerResponse } from "node:http";
import path from "node:path";
import type { AppConfig } from "./config.js";
import {
  configFilePath,
  replaceConfigInPlace,
  resolveUpstreamMedia,
  saveConfig,
} from "./config.js";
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
import {
  logDebug,
  logError,
  logInfo,
  logWarn,
  redactText,
  setLogLevel,
  summarizeText,
} from "./log.js";
import type { LogFieldValue } from "./log.js";
import { MediaLinkStore, parseMediaLinkToken } from "./mediaLinks.js";
import type { IssueBufferMediaLinkInput, IssueMediaLinkInput } from "./mediaLinks.js";
import { OAuthProvider } from "./oauth.js";
import type { AuthorizedClientSummary, PairingStatus, RevokeAllResult } from "./oauth.js";
import { sessionIdOf, SessionRegistry } from "./sessionRegistry.js";
import type { SessionSummary } from "./sessionRegistry.js";
import { getRuntimeIdentity } from "./status.js";
import { createTargetsFacade, defaultValidateLocalDir } from "./targetsFacade.js";
import type { TargetsFacade } from "./targetsFacade.js";
import { createToolCallStore } from "./toolCalls.js";
import type { ToolCallQueryOptions, ToolCallRecord } from "./toolCalls.js";
import { UpstreamManager } from "./upstreamManager.js";
import { transformUpstreamToolResult } from "./upstreamMedia.js";
import type { SessionWebMeta, WebSessionInput } from "./webSessionMeta.js";
import {
  createUpstreamsFacade,
  createUpstreamFacadeError,
  isUpstreamFacadeError,
  maskUpstreamUrlForDisplay,
  mergeUpstreamHeadersForMutation,
} from "./upstreamsFacade.js";
import type {
  MaskedUpstreamHeader,
  UpstreamFacadeError,
  UpstreamListSnapshot,
  UpstreamMediaLimitsInput,
  UpstreamMutationInput,
  UpstreamsFacade,
  UpstreamSummary,
  UpstreamUpsertInput,
} from "./upstreamsFacade.js";

export {
  createUpstreamsFacade,
  createUpstreamFacadeError,
  isUpstreamFacadeError,
  maskUpstreamUrlForDisplay,
  mergeUpstreamHeadersForMutation,
};
export type {
  MaskedUpstreamHeader,
  UpstreamFacadeError,
  UpstreamListSnapshot,
  UpstreamMediaLimitsInput,
  UpstreamMutationInput,
  UpstreamsFacade,
  UpstreamSummary,
  UpstreamUpsertInput,
};

const MCP_PATH = "/mcp";
/** 健康检查：无鉴权，面板可达性探测与排障（公网/本地）都打这里 */
const HEALTH_PATH = "/health";
const LISTEN_HOST = "127.0.0.1";
const RPC_INTERNAL_ERROR = -32603;

export interface ReloadRuntimeOptions {
  persist?: boolean;
  onBeforeReconcile?: () => Promise<void>;
}

export interface ReloadRuntimeResult {
  restartedService: boolean;
  generation: number;
}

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
  /** 进程内统一配置互斥锁：串行化启停、磁盘读写、内存配置更新、UpstreamManager.reconcile 与 list_changed 扇出 */
  withConfigLock<T>(fn: () => Promise<T>): Promise<T>;
  /** 统一配置热加载管线（锁内执行）：按需持久化、同步共享配置与脱敏集、更新媒体预算、执行增量 Diff 或核心字段变更时重启服务 */
  reloadRuntimeConfig(
    nextConfig: AppConfig | (() => AppConfig),
    options?: ReloadRuntimeOptions,
  ): Promise<ReloadRuntimeResult>;
  /** 受控上游 MCP 管理子门面（供面板上层端点调用） */
  upstreams: UpstreamsFacade;
  /** 多项目工作目标管理子门面 */
  targets: TargetsFacade;
  /** 列出全部活跃与有效持久化会话摘要 */
  listSessions(): SessionSummary[];
  /** 为指定会话绑定或清除工作目标 */
  setSessionTarget(sessionId: string, targetId: string | null): boolean;
  /** 读取指定会话关联的网页对话元数据 */
  getSessionMeta(sessionId: string): SessionWebMeta | undefined;
  /** 更新或清除指定会话关联的网页对话元数据 */
  setSessionMeta(sessionId: string, patch: WebSessionInput | null): boolean;
  /** 查询最近的结构化工具调用起止追踪记录 */
  queryToolCalls(options?: ToolCallQueryOptions): ToolCallRecord[];
  /** 主动终止指定会话并从持久化索引遗忘 */
  terminateSession(sessionId: string): Promise<boolean>;
  /** 清理全部休眠历史会话，返回清理数量 */
  pruneInactiveSessions(): number;
  /** 列出全部已注册/已授权 OAuth 客户端脱敏摘要 */
  listAuthorizedClients(): AuthorizedClientSummary[];
  /** 单客户端吊销 OAuth 授权与令牌 */
  revokeAuthorizedClient(clientId: string): boolean;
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
  const initialMediaLimits = resolveUpstreamMedia(config.upstreamMedia);
  const mediaLinks = new MediaLinkStore({
    maxBufferItemBytes: initialMediaLimits.maxImageMb * 1024 * 1024,
    maxBufferTotalBytes: initialMediaLimits.maxTotalMb * 1024 * 1024,
  });

  function syncMediaLimitsFromConfig(): void {
    const limits = resolveUpstreamMedia(config.upstreamMedia);
    mediaLinks.updateBufferLimits({
      maxBufferItemBytes: limits.maxImageMb * 1024 * 1024,
      maxBufferTotalBytes: limits.maxTotalMb * 1024 * 1024,
    });
  }

  /** 对外公布的 base：优先级 config.publicUrl > activePublicUrlProvider > config.tunnelUrl > 本机地址 */
  function publicBaseUrl(): string {
    const explicitPublic = config.publicUrl?.trim();
    if (explicitPublic) {
      return ensureHttpUrl(explicitPublic).replace(/\/+$/, "");
    }
    const providerUrl = activePublicUrlProvider?.()?.trim();
    if (providerUrl) {
      return ensureHttpUrl(providerUrl).replace(/\/+$/, "");
    }
    const tunnel = config.tunnelUrl?.trim();
    if (tunnel) {
      return ensureHttpUrl(tunnel).replace(/\/+$/, "");
    }
    return `http://127.0.0.1:${actualPort}`;
  }

  /** 单一活跃公网 origin：config.publicUrl 优先，否则经 provider 实时拉取（未绑定时回退 config.tunnelUrl），归一为纯 origin */
  function activePublicOrigin(): string | undefined {
    const raw =
      config.publicUrl?.trim() ||
      (activePublicUrlProvider ? activePublicUrlProvider() : config.tunnelUrl);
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

  function issueBufferMediaLink(input: IssueBufferMediaLinkInput): { url: string; expiresAt: number } | null {
    const origin = activePublicOrigin();
    if (!origin) return null;
    const issued = mediaLinks.issueBuffer(input);
    if (!issued) return null;
    return { url: `${origin}/media/${issued.token}`, expiresAt: issued.expiresAt };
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

  let sessions!: SessionRegistry;
  const toolCallStore = createToolCallStore();
  const upstreamManager = new UpstreamManager(config, {
    onToolsChanged: () => sessions?.notifyToolsListChanged(),
  });

  sessions = new SessionRegistry({
    config,
    storePath: sessionsStorePath,
    publicBaseUrl,
    issueMediaLink,
    upstreamManager,
    toolCallStore,
    transformUpstreamResult: (result) =>
      transformUpstreamToolResult(result, {
        hasActivePublicTunnel: () => Boolean(activePublicOrigin()),
        getMaxImageBytes: () => resolveUpstreamMedia(config.upstreamMedia).maxImageMb * 1024 * 1024,
        getMaxTextBytes: () => resolveUpstreamMedia(config.upstreamMedia).maxTextKb * 1024,
        issueBufferMediaLink,
      }),
  });

  /** 临时媒体链下载路由：方法校验先于消费、局部异常隐身兜底、大文件放宽超时；file 走执行层，buffer 直出内存 */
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

      let body: Buffer;
      let mimeType: string;
      if (record.kind === "buffer") {
        // 内存型临时媒体链不触碰执行层，Content-Type 严格取自魔数嗅探出的规范 MIME
        body = record.buffer;
        mimeType = record.mimeType;
      } else {
        const result = await getExecutor().readMediaBytes({
          root: record.root ?? config.root,
          path: record.targetPath,
        });
        if (res.destroyed || res.writableEnded) {
          return;
        }
        body = Buffer.from(result.data, "base64");
        mimeType = result.mime_type;
      }

      if (res.destroyed || res.writableEnded) {
        return;
      }
      res.writeHead(200, {
        ...SECURITY_HEADERS,
        "Content-Type": mimeType,
        "Content-Length": body.length,
        Connection: "close",
      });
      res.end(body);
      const clientIp = extractClientIp(req);
      logInfo("media.served", {
        path: "/media/***",
        kind: record.kind,
        mime: mimeType,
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

  let configLockChain: Promise<unknown> = Promise.resolve();
  function withConfigLock<T>(fn: () => Promise<T>): Promise<T> {
    const run = configLockChain.then(fn, fn);
    configLockChain = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  async function startUnlocked(): Promise<void> {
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
    syncMediaLimitsFromConfig();
    upstreamManager.start(config);
    guard.start();
    sessions.start();
    logInfo("service.start", {
      url: url(),
      auth: config.token ? "bearer+oauth" : "loopback_only",
    });
    // 启动后异步预热已启用的上游 MCP，使面板即时进入就绪态，同时绝不阻塞 /health 与服务启动
    void upstreamManager.listTools().catch(() => undefined);
  }

  async function stopUnlocked(): Promise<void> {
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
    await upstreamManager.stop();
    await closeExecutor();

    if (current) logInfo("service.stop", { url: url() });
  }

  async function start(): Promise<void> {
    await withConfigLock(() => startUnlocked());
  }

  async function stop(): Promise<void> {
    await withConfigLock(() => stopUnlocked());
  }

  async function applyRuntimeConfigUnlocked(
    nextConfig: AppConfig,
    options: ReloadRuntimeOptions = {},
  ): Promise<ReloadRuntimeResult> {
    const needsServiceRestart =
      config.port !== nextConfig.port ||
      config.root !== nextConfig.root ||
      config.token !== nextConfig.token ||
      config.transport !== nextConfig.transport;

    if (options.persist) {
      saveConfig(nextConfig);
    }

    replaceConfigInPlace(config, nextConfig);
    setLogLevel(config.logLevel);
    syncMediaLimitsFromConfig();

    if (options.onBeforeReconcile) {
      await options.onBeforeReconcile();
    }

    if (ready) {
      if (needsServiceRestart) {
        await stopUnlocked();
        await startUnlocked();
        return { restartedService: true, generation: upstreamManager.getGeneration() };
      }
      const res = await upstreamManager.reconcile(config);
      return { restartedService: false, generation: res.generation };
    }

    // 停服态下仅递增 generation 并刷新内存快照，绝不建连也不扇出 list_changed
    const res = await upstreamManager.reconcile(config, { stopped: true });
    return { restartedService: false, generation: res.generation };
  }

  async function reloadRuntimeConfig(
    nextConfig: AppConfig | (() => AppConfig),
    options: ReloadRuntimeOptions = {},
  ): Promise<ReloadRuntimeResult> {
    return withConfigLock(() => {
      const resolved = typeof nextConfig === "function" ? nextConfig() : nextConfig;
      return applyRuntimeConfigUnlocked(resolved, options);
    });
  }

  const upstreamsFacade = createUpstreamsFacade({
    config,
    isReady: () => ready,
    upstreamManager,
    withConfigLock,
    applyRuntimeConfigUnlocked,
    getStatuses: () => upstreamManager.getStatuses(),
    syncMediaLimitsFromConfig,
  });

  const targetsFacade = createTargetsFacade({
    getConfig: () => config,
    withConfigLock,
    saveConfig,
    validateLocalDir: defaultValidateLocalDir,
  });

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
    withConfigLock,
    reloadRuntimeConfig,
    upstreams: upstreamsFacade,
    targets: targetsFacade,
    listSessions: () => sessions.listSessions(),
    setSessionTarget: (sessionId: string, targetId: string | null) =>
      sessions.setSessionTarget(sessionId, targetId),
    getSessionMeta: (sessionId: string) => sessions.getSessionMeta(sessionId),
    setSessionMeta: (sessionId: string, patch: WebSessionInput | null) =>
      sessions.setSessionMeta(sessionId, patch),
    queryToolCalls: (options?: ToolCallQueryOptions) => toolCallStore.query(options),
    terminateSession: (sessionId: string) => sessions.terminateSession(sessionId),
    pruneInactiveSessions: () => sessions.pruneInactiveSessions(),
    listAuthorizedClients: () => oauth.listAuthorizedClients(),
    revokeAuthorizedClient: (clientId: string) => oauth.revokeClient(clientId),
  };
}
