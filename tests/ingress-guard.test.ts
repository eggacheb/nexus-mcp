import type { IncomingMessage } from "node:http";
import { describe, expect, it } from "vitest";
import type { AppConfig } from "../src/config.js";
import { IngressGuard } from "../src/ingressGuard.js";
import { MAX_MEDIA_LINKS, MEDIA_LINK_TTL_MS, MediaLinkStore } from "../src/mediaLinks.js";
import { createMockReq, createMockRes, makeTestConfig } from "./support/httpMock.js";

function makeConfig(overrides: Partial<AppConfig> = {}): AppConfig {
  return makeTestConfig({ tunnelUrl: "https://mcp.example.com", ...overrides });
}

function makeGuard(options: {
  config?: AppConfig;
  now?: () => number;
  isGoogleIp?: (ip: string | undefined) => boolean;
  isPairingOpen?: () => boolean;
  validateAccessToken?: (token: string) => boolean;
  probeSecret?: string;
} = {}) {
  let started = 0;
  let stopped = 0;
  const guard = new IngressGuard({
    config: options.config ?? makeConfig(),
    now: options.now ?? (() => 1_700_000_000_000),
    probeSecret: options.probeSecret ?? "probe-secret-xyz",
    googleCidr: {
      matches: (ip) => (options.isGoogleIp ? options.isGoogleIp(ip) : ip === "192.178.1.1"),
      startBackgroundRefresh: () => {
        started += 1;
      },
      stop: () => {
        stopped += 1;
      },
    },
    isPairingOpen: options.isPairingOpen ?? (() => false),
    validateAccessToken: options.validateAccessToken ?? ((t) => t === "oauth-access-ok"),
    wwwAuthenticate: (err) => (err ? `Bearer error="${err}"` : "Bearer"),
  });
  return { guard, getLifecycle: () => ({ started, stopped }) };
}

describe("IngressGuard 纯内存单测", () => {
  it("google 模式下按路径校验探针头、图标静默 404（不计拦截）、UA 与 Google CIDR", () => {
    const { guard, getLifecycle } = makeGuard();
    guard.start();
    expect(getLifecycle()).toEqual({ started: 1, stopped: 0 });

    // 1) 公网 /health 缺探针头 -> 404 且计入拦截
    const healthNoProbe = createMockRes();
    const ok1 = guard.enforceIngressGate(
      createMockReq({ method: "GET", url: "/health", headers: { "cf-connecting-ip": "1.2.3.4" } }),
      healthNoProbe.res,
      "/health",
    );
    expect(ok1).toBe(false);
    expect(healthNoProbe.statusCode).toBe(404);
    expect(guard.blockedCount()).toBe(1);

    // 2) 公网 /health 带正确探针头 -> 200 { ok: true }
    const healthProbe = createMockRes();
    const ok2 = guard.enforceIngressGate(
      createMockReq({
        method: "GET",
        url: "/health",
        headers: { "cf-connecting-ip": "1.2.3.4", "x-nexus-probe": guard.probeToken() },
      }),
      healthProbe.res,
      "/health",
    );
    expect(ok2).toBe(false);
    expect(healthProbe.statusCode).toBe(200);
    expect(JSON.parse(healthProbe.body)).toEqual({ ok: true });
    expect(guard.blockedCount()).toBe(1);

    // 3) 公网 /favicon.ico 隐身 404 且不污染拦截计数
    const iconRes = createMockRes();
    const ok3 = guard.enforceIngressGate(
      createMockReq({ method: "GET", url: "/favicon.ico", headers: { "cf-connecting-ip": "1.2.3.4" } }),
      iconRes.res,
      "/favicon.ico",
    );
    expect(ok3).toBe(false);
    expect(iconRes.statusCode).toBe(404);
    expect(guard.blockedCount()).toBe(1);

    // 4) 公网 /mcp 错误 UA -> 404 且计入拦截
    const badUaRes = createMockRes();
    const ok4 = guard.enforceIngressGate(
      createMockReq({
        headers: { "cf-connecting-ip": "192.178.1.1", "user-agent": "curl/8.0" },
      }),
      badUaRes.res,
      "/mcp",
    );
    expect(ok4).toBe(false);
    expect(badUaRes.statusCode).toBe(404);
    expect(guard.blockedCount()).toBe(2);

    // 5) 公网 /mcp 正确 UA 但非 Google IP -> 404 且计入拦截
    const badIpRes = createMockRes();
    const ok5 = guard.enforceIngressGate(
      createMockReq({
        headers: { "cf-connecting-ip": "8.8.8.8", "user-agent": "Google" },
      }),
      badIpRes.res,
      "/mcp",
    );
    expect(ok5).toBe(false);
    expect(badIpRes.statusCode).toBe(404);
    expect(guard.blockedCount()).toBe(3);

    // 6) 公网 /mcp Google IP + Google UA -> 放行
    const goodRes = createMockRes();
    const ok6 = guard.enforceIngressGate(
      createMockReq({
        headers: { "cf-connecting-ip": "192.178.1.1", "user-agent": "Google" },
      }),
      goodRes.res,
      "/mcp",
    );
    expect(ok6).toBe(true);
    expect(goodRes.ended).toBe(false);

    // 7) 公网 /oauth/authorize 交由阶段 ② 配对锁处理，入口门禁直接放行
    const authzRes = createMockRes();
    const ok7 = guard.enforceIngressGate(
      createMockReq({
        method: "GET",
        url: "/oauth/authorize",
        headers: { "cf-connecting-ip": "9.9.9.9", "user-agent": "Mozilla/5.0" },
      }),
      authzRes.res,
      "/oauth/authorize",
    );
    expect(ok7).toBe(true);

    guard.stop();
    expect(getLifecycle()).toEqual({ started: 1, stopped: 1 });
  });

  it("配对锁关闭时拦截公网 /oauth/register 与 /oauth/authorize，放行本机与开放窗口", () => {
    let pairingOpen = false;
    const { guard } = makeGuard({ isPairingOpen: () => pairingOpen });

    const pubLocked = createMockRes();
    expect(
      guard.enforcePairingLock(
        createMockReq({ headers: { "cf-connecting-ip": "192.178.1.1" } }),
        pubLocked.res,
        "/oauth/register",
      ),
    ).toBe(false);
    expect(pubLocked.statusCode).toBe(404);

    // 本机直连不受配对锁限制
    const localRes = createMockRes();
    expect(
      guard.enforcePairingLock(createMockReq({ remoteAddress: "127.0.0.1" }), localRes.res, "/oauth/authorize"),
    ).toBe(true);

    // 开启配对窗口后公网放行
    pairingOpen = true;
    const pubOpen = createMockRes();
    expect(
      guard.enforcePairingLock(
        createMockReq({ headers: { "cf-connecting-ip": "192.178.1.1" } }),
        pubOpen.res,
        "/oauth/authorize",
      ),
    ).toBe(true);
  });

  it("/mcp Host 与 Origin 校验支持动态公网域名同步并拒绝跨站/跨端口 Origin", () => {
    const { guard } = makeGuard();

    // 未同步临时隧道域名时拒绝
    const beforeSync = createMockRes();
    expect(
      guard.enforceMcpHostAndOrigin(
        createMockReq({ headers: { host: "quick-abc.trycloudflare.com" } }),
        beforeSync.res,
      ),
    ).toBe(false);
    expect(beforeSync.statusCode).toBe(403);

    // 同步动态公网域名后放行同源 https Origin
    guard.setDynamicPublicUrls(["https://quick-abc.trycloudflare.com"]);
    const afterSync = createMockRes();
    expect(
      guard.enforceMcpHostAndOrigin(
        createMockReq({
          headers: {
            host: "quick-abc.trycloudflare.com",
            origin: "https://quick-abc.trycloudflare.com",
          },
        }),
        afterSync.res,
      ),
    ).toBe(true);

    // 拒绝 Origin: null 与跨端口 loopback Origin
    const nullOrigin = createMockRes();
    expect(
      guard.enforceMcpHostAndOrigin(
        createMockReq({ headers: { host: "127.0.0.1:8787", origin: "null" } }),
        nullOrigin.res,
      ),
    ).toBe(false);
    expect(nullOrigin.statusCode).toBe(403);

    const wrongPort = createMockRes();
    expect(
      guard.enforceMcpHostAndOrigin(
        createMockReq({ headers: { host: "127.0.0.1:8787", origin: "http://127.0.0.1:9999" } }),
        wrongPort.res,
      ),
    ).toBe(false);
    expect(wrongPort.statusCode).toBe(403);
  });

  it("invalid_token 按 IP 滑动窗超过 10 次触发 429 锁定 5 分钟，不误伤无凭据探测且到期自动解封", () => {
    let now = 1_700_000_000_000;
    const { guard } = makeGuard({ now: () => now });

    // 前 10 次错误令牌均返回 401
    for (let i = 0; i < 10; i++) {
      const r = createMockRes();
      expect(
        guard.enforceAuth(
          createMockReq({
            headers: {
              "cf-connecting-ip": "203.0.113.10",
              authorization: "Bearer wrong-token",
            },
          }),
          r.res,
        ),
      ).toBe(false);
      expect(r.statusCode).toBe(401);
      expect(r.headers["www-authenticate"]).toBe('Bearer error="invalid_token"');
    }

    // 第 11 次触发 429 锁定
    const lockedRes = createMockRes();
    expect(
      guard.enforceAuth(
        createMockReq({
          headers: {
            "cf-connecting-ip": "203.0.113.10",
            authorization: "Bearer wrong-token",
          },
        }),
        lockedRes.res,
      ),
    ).toBe(false);
    expect(lockedRes.statusCode).toBe(429);

    // 锁定期间即使换正确令牌也仍回 429
    const blockedValid = createMockRes();
    expect(
      guard.enforceAuth(
        createMockReq({
          headers: {
            "cf-connecting-ip": "203.0.113.10",
            authorization: "Bearer secret-token-123",
          },
        }),
        blockedValid.res,
      ),
    ).toBe(false);
    expect(blockedValid.statusCode).toBe(429);

    // 但锁定期间无凭据探测仍走 401（不误伤 OAuth 发现）
    const unauthProbe = createMockRes();
    expect(
      guard.enforceAuth(
        createMockReq({
          method: "HEAD",
          headers: { "cf-connecting-ip": "203.0.113.10" },
        }),
        unauthProbe.res,
      ),
    ).toBe(false);
    expect(unauthProbe.statusCode).toBe(401);

    // 5 分钟后自动解封，静态令牌与 OAuth 令牌均恢复放行
    now += 5 * 60 * 1000;
    const afterUnlock = createMockRes();
    expect(
      guard.enforceAuth(
        createMockReq({
          headers: {
            "cf-connecting-ip": "203.0.113.10",
            authorization: "Bearer oauth-access-ok",
          },
        }),
        afterUnlock.res,
      ),
    ).toBe(true);

    // 滑动窗衰减与按 IP 隔离：IP B 先打 10 次错令牌，推进 > 60s 后旧记录滑出，第 11 次不再触发 429
    for (let i = 0; i < 10; i++) {
      const r = createMockRes();
      guard.enforceAuth(
        createMockReq({
          headers: {
            "cf-connecting-ip": "203.0.113.20",
            authorization: "Bearer wrong-token",
          },
        }),
        r.res,
      );
      expect(r.statusCode).toBe(401);
    }
    now += 61_000;
    const afterWindowDecay = createMockRes();
    guard.enforceAuth(
      createMockReq({
        headers: {
          "cf-connecting-ip": "203.0.113.20",
          authorization: "Bearer wrong-token",
        },
      }),
      afterWindowDecay.res,
    );
    expect(afterWindowDecay.statusCode).toBe(401);

    // IP C 独立触发锁定期间，IP D 持有效令牌不受连坐
    for (let i = 0; i < 11; i++) {
      guard.enforceAuth(
        createMockReq({
          headers: {
            "cf-connecting-ip": "203.0.113.30",
            authorization: "Bearer wrong-token",
          },
        }),
        createMockRes().res,
      );
    }
    const otherIp = createMockRes();
    expect(
      guard.enforceAuth(
        createMockReq({
          headers: {
            "cf-connecting-ip": "203.0.113.40",
            authorization: "Bearer secret-token-123",
          },
        }),
        otherIp.res,
      ),
    ).toBe(true);
  });

  it("入口门禁覆盖 any 模式、OpenAuth 精确 UA、未授权路径计数与 /oauth/authorize 配对锁", () => {
    const anyConfig = makeConfig({ ingressMode: "any" });
    const { guard: anyGuard } = makeGuard({ config: anyConfig });

    // any 模式下公网 /health 返回 200 {"ok":true} 且普通路径放行
    const anyHealth = createMockRes();
    expect(
      anyGuard.enforceIngressGate(
        createMockReq({ method: "GET", url: "/health", headers: { "cf-connecting-ip": "198.51.100.1" } }),
        anyHealth.res,
        "/health",
      ),
    ).toBe(false);
    expect(anyHealth.statusCode).toBe(200);
    expect(JSON.parse(anyHealth.body)).toEqual({ ok: true });

    const anyMcp = createMockRes();
    expect(
      anyGuard.enforceIngressGate(
        createMockReq({ headers: { "cf-connecting-ip": "198.51.100.1", "user-agent": "curl/8.0" } }),
        anyMcp.res,
        "/mcp",
      ),
    ).toBe(true);

    // google 模式下 /oauth/register 与 /oauth/token 要求精确 OpenAuth UA，未知路径计入 blockedCount
    const { guard: googleGuard } = makeGuard({ isPairingOpen: () => false });
    const badUaRegister = createMockRes();
    expect(
      googleGuard.enforceIngressGate(
        createMockReq({
          url: "/oauth/register",
          headers: { "cf-connecting-ip": "192.178.1.1", "user-agent": "Google" },
        }),
        badUaRegister.res,
        "/oauth/register",
      ),
    ).toBe(false);
    expect(badUaRegister.statusCode).toBe(404);
    expect(googleGuard.blockedCount()).toBe(1);

    const okUaToken = createMockRes();
    expect(
      googleGuard.enforceIngressGate(
        createMockReq({
          url: "/oauth/token",
          headers: { "cf-connecting-ip": "192.178.1.1", "user-agent": "OpenAuth" },
        }),
        okUaToken.res,
        "/oauth/token",
      ),
    ).toBe(true);

    const unknownPath = createMockRes();
    expect(
      googleGuard.enforceIngressGate(
        createMockReq({
          url: "/wp-admin",
          headers: { "cf-connecting-ip": "192.178.1.1", "user-agent": "Google" },
        }),
        unknownPath.res,
        "/wp-admin",
      ),
    ).toBe(false);
    expect(unknownPath.statusCode).toBe(404);
    expect(googleGuard.blockedCount()).toBe(2);

    // 配对锁拦截 /oauth/authorize 返回 404 且不污染 blockedCount
    const lockedAuthz = createMockRes();
    expect(
      googleGuard.enforcePairingLock(
        createMockReq({
          method: "GET",
          url: "/oauth/authorize",
          headers: { "cf-connecting-ip": "192.178.1.1" },
        }),
        lockedAuthz.res,
        "/oauth/authorize",
      ),
    ).toBe(false);
    expect(lockedAuthz.statusCode).toBe(404);
    expect(JSON.parse(lockedAuthz.body)).toEqual({ error: "Not Found" });
    expect(lockedAuthz.headers["x-content-type-options"]).toBe("nosniff");
    expect(lockedAuthz.headers["cache-control"]).toBe("no-store");
    expect(lockedAuthz.headers["referrer-policy"]).toBe("no-referrer");
    expect(lockedAuthz.headers["x-robots-tag"]).toBe("noindex, nofollow");
    expect(googleGuard.blockedCount()).toBe(2);
  });

  it("防爆破表满 1000 IP 时队首活跃攻击者不会自淘汰清零绕过 429，且新 IP 触发最旧非活跃条目淘汰", () => {
    const now = 1_700_000_000_000;
    const { guard } = makeGuard({ now: () => now });

    // 先让 attacker-0 累计 9 次失败，再填满其余 999 个不同 IP 使表恰好满 1000
    for (let i = 0; i < 9; i++) {
      const r = createMockRes();
      guard.enforceAuth(
        createMockReq({
          headers: { "cf-connecting-ip": "198.51.100.0", authorization: "Bearer wrong" },
        }),
        r.res,
      );
      expect(r.statusCode).toBe(401);
    }
    for (let i = 1; i < 1_000; i++) {
      guard.enforceAuth(
        createMockReq({
          headers: { "cf-connecting-ip": `198.51.${Math.floor(i / 256)}.${i % 256}`, authorization: "Bearer wrong" },
        }),
        createMockRes().res,
      );
    }

    // 第 10 次在表满 1000 时更新 attacker-0（真正走满表更新路径并刷新 LRU 位置，不能自我淘汰清零）
    const tenth = createMockRes();
    guard.enforceAuth(
      createMockReq({
        headers: { "cf-connecting-ip": "198.51.100.0", authorization: "Bearer wrong" },
      }),
      tenth.res,
    );
    expect(tenth.statusCode).toBe(401);

    // 再塞入第 1001 个新 IP 触发 pruneBoundedMap 淘汰最旧非活跃 IP（198.51.0.1），attacker-0 已刷新至队尾仍保留
    const overflow = createMockRes();
    guard.enforceAuth(
      createMockReq({
        headers: { "cf-connecting-ip": "198.51.200.1", authorization: "Bearer wrong" },
      }),
      overflow.res,
    );
    expect(overflow.statusCode).toBe(401);

    // 第 11 次来自 attacker-0 的错令牌必须触发 429
    const eleventh = createMockRes();
    guard.enforceAuth(
      createMockReq({
        headers: { "cf-connecting-ip": "198.51.100.0", authorization: "Bearer wrong" },
      }),
      eleventh.res,
    );
    expect(eleventh.statusCode).toBe(429);
  });

  it("串联门禁顺序与无静态令牌本机鉴权分支：前级隐身 404 优先截断后级 403/401/429", () => {
    const { guard } = makeGuard({ isPairingOpen: () => false });

    // 同时违背阶段①（非 Google IP/UA）与阶段③（非法 Host）和阶段④（错令牌）的公网请求，串联执行必须止步于阶段①隐身 404
    const runPipeline = (g: IngressGuard, req: IncomingMessage, pathname: string) => {
      const res = createMockRes();
      if (!g.enforceIngressGate(req, res.res, pathname)) return { stage: 1, res };
      if (!g.enforcePairingLock(req, res.res, pathname)) return { stage: 2, res };
      if (!g.enforceMcpHostAndOrigin(req, res.res)) return { stage: 3, res };
      if (!g.enforceAuth(req, res.res)) return { stage: 4, res };
      return { stage: 5, res };
    };

    const badReq = createMockReq({
      method: "POST",
      url: "/mcp",
      headers: {
        "cf-connecting-ip": "198.51.100.99",
        "user-agent": "EvilBot/1.0",
        host: "evil.example.com",
        authorization: "Bearer wrong-token",
      },
    });
    const out1 = runPipeline(guard, badReq, "/mcp");
    expect(out1.stage).toBe(1);
    expect(out1.res.statusCode).toBe(404);
    expect(JSON.parse(out1.res.body)).toEqual({ error: "Not Found" });
    expect(out1.res.headers["x-content-type-options"]).toBe("nosniff");

    // 阶段①放行 /oauth/authorize 后，阶段②配对锁截断为 404
    const authzOut = runPipeline(
      guard,
      createMockReq({
        method: "GET",
        url: "/oauth/authorize",
        headers: { "cf-connecting-ip": "198.51.100.88" },
      }),
      "/oauth/authorize",
    );
    expect(authzOut.stage).toBe(2);
    expect(authzOut.res.statusCode).toBe(404);

    // 阶段③非法 Host 403 截断，不得进入阶段④计入 invalid_token 防爆破
    const hostFailOut = runPipeline(
      guard,
      createMockReq({
        method: "POST",
        url: "/mcp",
        headers: {
          "cf-connecting-ip": "192.178.1.1",
          "user-agent": "Google",
          host: "evil.example.com",
          authorization: "Bearer wrong-token",
        },
      }),
      "/mcp",
    );
    expect(hostFailOut.stage).toBe(3);
    expect(hostFailOut.res.statusCode).toBe(403);

    // Bearer 头含多余尾随段（"Bearer secret-token trailing"）必须被阶段④拒绝返回 401
    const trailingAuth = createMockRes();
    expect(
      guard.enforceAuth(
        createMockReq({ headers: { authorization: "Bearer secret-token trailing" } }),
        trailingAuth.res,
      ),
    ).toBe(false);
    expect(trailingAuth.statusCode).toBe(401);

    // 无静态令牌时：拒绝非回环来源、带代理头及非法 Host，放行合法回环请求
    const { guard: noTokGuard } = makeGuard({ config: makeConfig({ token: "" }) });
    const nonLoopback = createMockRes();
    expect(
      noTokGuard.enforceAuth(
        createMockReq({ remoteAddress: "203.0.113.5", headers: { host: "127.0.0.1:8787" } }),
        nonLoopback.res,
      ),
    ).toBe(false);
    expect(nonLoopback.statusCode).toBe(403);

    const proxied = createMockRes();
    expect(
      noTokGuard.enforceAuth(
        createMockReq({
          remoteAddress: "127.0.0.1",
          headers: { host: "127.0.0.1:8787", "x-forwarded-for": "1.2.3.4" },
        }),
        proxied.res,
      ),
    ).toBe(false);
    expect(proxied.statusCode).toBe(403);

    const badHost = createMockRes();
    expect(
      noTokGuard.enforceAuth(
        createMockReq({ remoteAddress: "127.0.0.1", headers: { host: "evil.com" } }),
        badHost.res,
      ),
    ).toBe(false);
    expect(badHost.statusCode).toBe(403);

    const okLocal = createMockRes();
    expect(
      noTokGuard.enforceAuth(
        createMockReq({ remoteAddress: "127.0.0.1", headers: { host: "127.0.0.1:8787" } }),
        okLocal.res,
      ),
    ).toBe(true);
  });

  it("临时媒体链 /media/<token> 入口门禁矩阵（分支 B：google 模式校验 Google-Agent UA，非法路径走 path_not_allowed，any 与本机直连放行）", () => {
    const { guard } = makeGuard({ isGoogleIp: () => false });

    // 1) google 模式：合规 Google-Agent UA + 非 Google IP 放行（分支 B）
    const okGoogleUa = createMockRes();
    expect(
      guard.enforceIngressGate(
        createMockReq({
          headers: {
            "cf-connecting-ip": "198.51.100.77",
            "user-agent": "Mozilla/5.0 (compatible; Google-Agent; +https://developers.google.com/)",
          },
        }),
        okGoogleUa.res,
        "/media/ValidToken_123-abc",
      ),
    ).toBe(true);
    expect(guard.blockedCount()).toBe(0);

    // 2) google 模式：非合规 UA（或缺失 UA）隐身 404
    const badUa = createMockRes();
    expect(
      guard.enforceIngressGate(
        createMockReq({
          headers: { "cf-connecting-ip": "198.51.100.77", "user-agent": "curl/8.5.0" },
        }),
        badUa.res,
        "/media/ValidToken_123-abc",
      ),
    ).toBe(false);
    expect(badUa.statusCode).toBe(404);
    expect(JSON.parse(badUa.body)).toEqual({ error: "Not Found" });

    // 3) google 模式：非法空路径 /media/ 与多段路径 /media/a/b 走 path_not_allowed 返回隐身 404
    for (const illegalPath of ["/media/", "/media/a/b"]) {
      const badPath = createMockRes();
      expect(
        guard.enforceIngressGate(
          createMockReq({
            headers: {
              "cf-connecting-ip": "198.51.100.77",
              "user-agent": "Mozilla/5.0 (compatible; Google-Agent)",
            },
          }),
          badPath.res,
          illegalPath,
        ),
      ).toBe(false);
      expect(badPath.statusCode).toBe(404);
      expect(JSON.parse(badPath.body)).toEqual({ error: "Not Found" });
    }
    expect(guard.blockedCount()).toBe(3);

    // 4) ingressMode: "any" 无 UA 放行
    const { guard: anyGuard } = makeGuard({ config: makeConfig({ ingressMode: "any" }) });
    const okAny = createMockRes();
    expect(
      anyGuard.enforceIngressGate(
        createMockReq({ headers: { "cf-connecting-ip": "198.51.100.77" } }),
        okAny.res,
        "/media/ValidToken_123-abc",
      ),
    ).toBe(true);

    // 5) 无代理头本机回环直连放行
    const okLoopback = createMockRes();
    expect(
      guard.enforceIngressGate(
        createMockReq({ remoteAddress: "127.0.0.1", headers: {} }),
        okLoopback.res,
        "/media/ValidToken_123-abc",
      ),
    ).toBe(true);
  });

  it("MediaLinkStore 精确校验 180 秒 TTL 边界、消费后跨 TTL 不中断、64 条容量淘汰与 clear()", () => {
    let clock = 1_700_000_000_000;
    const store = new MediaLinkStore({ now: () => clock });
    const sample = {
      targetPath: "/sandbox/a.png",
      relPath: "a.png",
      mimeType: "image/png",
      expectedBytes: 128,
    };

    // 1) 180 秒精确边界：t + 179_999 有效，t + 180_000 过期失效
    const nearExpiry = store.issue(sample);
    clock += MEDIA_LINK_TTL_MS - 1;
    const consumed = store.consume(nearExpiry.token);
    expect(consumed).not.toBeNull();
    expect(consumed?.kind).toBe("file");
    if (consumed?.kind === "file") {
      expect(consumed.targetPath).toBe("/sandbox/a.png");
    }

    // 消费后继续推进时钟越过 expiresAt，已取出的记录仍完整可用（传输不被 TTL 中断）
    clock += 60_000;
    if (consumed?.kind === "file") {
      expect(consumed.targetPath).toBe("/sandbox/a.png");
    }
    expect(consumed?.mimeType).toBe("image/png");
    expect(store.consume(nearExpiry.token)).toBeNull();

    // 恰好到达 expiresAt 立即失效
    const exactExpiry = store.issue(sample);
    clock += MEDIA_LINK_TTL_MS;
    expect(store.consume(exactExpiry.token)).toBeNull();

    // 2) 容量上限（64 条）：满额时优先清过期项而不误杀活跃项
    store.clear();
    const expiredBatch: string[] = [];
    for (let i = 0; i < 10; i += 1) {
      expiredBatch.push(store.issue({ ...sample, relPath: `old-${i}.png` }).token);
    }
    clock += MEDIA_LINK_TTL_MS; // 前 10 条已过期
    const liveBatch: string[] = [];
    for (let i = 0; i < MAX_MEDIA_LINKS - 10; i += 1) {
      liveBatch.push(store.issue({ ...sample, relPath: `live-${i}.png` }).token);
    }
    expect(store.size()).toBe(MAX_MEDIA_LINKS);
    // 再签发 1 条：应优先清掉 10 条过期项，保留所有 liveBatch
    const afterPrune = store.issue({ ...sample, relPath: "after-prune.png" });
    expect(store.size()).toBe(MAX_MEDIA_LINKS - 10 + 1);
    expect(store.consume(liveBatch[0]!)).not.toBeNull();
    expect(store.consume(afterPrune.token)).not.toBeNull();

    // 3) 全部为活跃项达到 64 条满额时，再签发淘汰最旧项
    store.clear();
    const fullLive: string[] = [];
    for (let i = 0; i < MAX_MEDIA_LINKS; i += 1) {
      fullLive.push(store.issue({ ...sample, relPath: `f-${i}.png` }).token);
    }
    expect(store.size()).toBe(MAX_MEDIA_LINKS);
    const overflow = store.issue({ ...sample, relPath: "overflow.png" });
    expect(store.size()).toBe(MAX_MEDIA_LINKS);
    expect(store.consume(fullLive[0]!)).toBeNull();
    expect(store.consume(fullLive[1]!)).not.toBeNull();
    expect(store.consume(overflow.token)).not.toBeNull();

    // 4) clear() 立即清空所有未消费令牌
    const pending = store.issue(sample);
    store.clear();
    expect(store.size()).toBe(0);
    expect(store.consume(pending.token)).toBeNull();
  });
});
