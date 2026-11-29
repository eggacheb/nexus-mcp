import { describe, expect, it } from "vitest";
import crypto from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { createMcpService } from "../src/mcpService.js";
import { freePort, projectRoot, startServer } from "./support/server.js";

const EXPECTED_SECURITY_HEADERS: Record<string, string> = {
  "x-content-type-options": "nosniff",
  "cache-control": "no-store",
  "referrer-policy": "no-referrer",
  "x-robots-tag": "noindex, nofollow",
};

function expectSecurityHeaders(res: Response): void {
  for (const [name, value] of Object.entries(EXPECTED_SECURITY_HEADERS)) {
    expect(res.headers.get(name), `missing or mismatched header ${name}`).toBe(value);
  }
}

describe("Ticket 01: 全路径隐身 404、全局安全响应头与 /health 探针头", () => {
  it("8787 未匹配路径与未匹配 /oauth/* 统一返回极简 404 {\"error\":\"Not Found\"} 并带全局安全头", async () => {
    const server = await startServer({ token: "t01-secret-token" });
    try {
      const paths = [
        { method: "GET", path: "/" },
        { method: "GET", path: "/unknown-path" },
        { method: "GET", path: "/oauth/unknown" },
        { method: "DELETE", path: "/oauth/token" },
        { method: "POST", path: "/.well-known/oauth-authorization-server" },
      ];
      for (const { method, path } of paths) {
        const res = await fetch(`http://127.0.0.1:${server.port}${path}`, { method });
        expect(res.status, `${method} ${path}`).toBe(404);
        expectSecurityHeaders(res);
        expect(await res.json()).toEqual({ error: "Not Found" });
      }

      // oauth.ts 正常 JSON 与 HTML 响应同样附带全局安全头
      const metaRes = await fetch(`http://127.0.0.1:${server.port}/.well-known/oauth-authorization-server`);
      expect(metaRes.status).toBe(200);
      expectSecurityHeaders(metaRes);

      const authPageRes = await fetch(`http://127.0.0.1:${server.port}/oauth/authorize`);
      expect(authPageRes.status).toBe(200);
      expectSecurityHeaders(authPageRes);
    } finally {
      await server.stop();
    }
  }, 20_000);

  it("本机直连 /health 返回完整运行指纹；公网 /health 在默认 google 模式下无探针头回 404，在 any 模式下回 200 {\"ok\":true} 且不泄露指纹", async () => {
    // 默认 ingressMode 为 google
    const googleServer = await startServer({ token: "t01-google-token", logLevel: "debug" });
    try {
      const localRes = await fetch(`http://127.0.0.1:${googleServer.port}/health`);
      expect(localRes.status).toBe(200);
      expectSecurityHeaders(localRes);
      const localBody = (await localRes.json()) as Record<string, unknown>;
      expect(localBody.ok).toBe(true);
      expect(typeof localBody.pid).toBe("number");
      expect(typeof localBody.buildId).toBe("string");
      expect(typeof localBody.version).toBe("string");

      // 模拟经 cloudflared 转发的公网请求（带 CF-Connecting-IP）
      const publicNoProbe = await fetch(`http://127.0.0.1:${googleServer.port}/health`, {
        headers: { "CF-Connecting-IP": "1.2.3.4" },
      });
      expect(publicNoProbe.status).toBe(404);
      expectSecurityHeaders(publicNoProbe);
      expect(await publicNoProbe.json()).toEqual({ error: "Not Found" });

      // 错误的 X-Nexus-Probe 同样返回 404
      const publicWrongProbe = await fetch(`http://127.0.0.1:${googleServer.port}/health`, {
        headers: { "CF-Connecting-IP": "1.2.3.4", "X-Nexus-Probe": "wrong-probe-value" },
      });
      expect(publicWrongProbe.status).toBe(404);
      expect(await publicWrongProbe.json()).toEqual({ error: "Not Found" });

      // 日志严禁出现 X-Nexus-Probe 或 authorization 字样
      const logs = googleServer.stderrText().toLowerCase();
      expect(logs).not.toContain("x-nexus-probe");
      expect(logs).not.toContain("wrong-probe-value");
      expect(logs).not.toContain("authorization");
    } finally {
      await googleServer.stop();
    }

    // ingressMode: "any"
    const anyServer = await startServer({ token: "t01-any-token", ingressMode: "any" });
    try {
      const publicAny = await fetch(`http://127.0.0.1:${anyServer.port}/health`, {
        headers: { "CF-Connecting-IP": "1.2.3.4" },
      });
      expect(publicAny.status).toBe(200);
      expectSecurityHeaders(publicAny);
      const anyBody = (await publicAny.json()) as Record<string, unknown>;
      expect(anyBody).toEqual({ ok: true });
      expect(anyBody.pid).toBeUndefined();
      expect(anyBody.buildId).toBeUndefined();
      expect(anyBody.version).toBeUndefined();
    } finally {
      await anyServer.stop();
    }
  }, 20_000);

  it("面板公网可达性探测在 google 模式下透传 X-Nexus-Probe 返回 200，且不写入服务日志", async () => {
    // 启一个本地反向代理模拟 cloudflared：给转发给 8787 的请求加上 CF-Connecting-IP
    let targetPort = 0;
    const proxyPort = await freePort();
    let seenProbeHeader = "";
    const proxy = http.createServer((req, res) => {
      const headers: Record<string, string | string[] | undefined> = {
        ...req.headers,
        "cf-connecting-ip": "203.0.113.55",
      };
      const probe = req.headers["x-nexus-probe"];
      if (typeof probe === "string") seenProbeHeader = probe;
      const upstream = http.request(
        {
          host: "127.0.0.1",
          port: targetPort,
          path: req.url,
          method: req.method,
          headers,
        },
        (upRes) => {
          res.writeHead(upRes.statusCode ?? 502, upRes.headers);
          upRes.pipe(res);
        },
      );
      req.pipe(upstream);
    });
    await new Promise<void>((resolve) => proxy.listen(proxyPort, "127.0.0.1", resolve));

    const server = await startServer({
      token: "t01-probe-token",
      logLevel: "debug",
      tunnelUrl: `http://127.0.0.1:${proxyPort}`,
    });
    targetPort = server.port;

    try {
      // 不带探针头直接打模拟公网代理的 /health -> 404
      const directPublic = await fetch(`http://127.0.0.1:${proxyPort}/health`);
      expect(directPublic.status).toBe(404);

      // 通过面板触发公网可达性探测 -> 携带 X-Nexus-Probe，返回 ok: true, status: 200
      const probeRes = await fetch(`${server.panelUrl}/api/tunnel`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Origin: server.panelUrl,
        },
        body: JSON.stringify({ action: "probe" }),
      });
      expect(probeRes.status).toBe(200);
      const data = (await probeRes.json()) as { probe: { ok: boolean; status?: number } };
      expect(data.probe.ok).toBe(true);
      expect(data.probe.status).toBe(200);
      expect(seenProbeHeader.length).toBeGreaterThanOrEqual(16);

      // 日志中严禁出现探针值与 X-Nexus-Probe 字样
      const stderr = server.stderrText();
      expect(stderr).not.toContain(seenProbeHeader);
      expect(stderr.toLowerCase()).not.toContain("x-nexus-probe");
    } finally {
      await server.stop();
      await new Promise<void>((resolve) => proxy.close(() => resolve()));
    }
  }, 20_000);
});

describe("Ticket 02: 公网入口门禁（google / any）与面板热切换", () => {
  it("google 模式下放行 Google CIDR + 精确 UA，拦截非 Google 与公网静态图标，且图标不污染拦截计数", async () => {
    const server = await startServer({
      token: "t02-ingress-token",
      logLevel: "debug",
      env: { NEXUS_GOOGLE_CIDR_URL: "off" },
    });
    try {
      // 1. 非 Google IP 访问 /mcp、/.well-known/*、/oauth/register、/oauth/token 一律极简 404
      const blockedPaths = [
        { path: "/mcp", method: "POST", ua: "Google" },
        { path: "/.well-known/oauth-protected-resource", method: "GET", ua: "Google" },
        { path: "/oauth/register", method: "POST", ua: "OpenAuth" },
        { path: "/oauth/token", method: "POST", ua: "OpenAuth" },
      ];
      for (const item of blockedPaths) {
        const res = await fetch(`http://127.0.0.1:${server.port}${item.path}`, {
          method: item.method,
          headers: { "CF-Connecting-IP": "203.0.113.88", "User-Agent": item.ua },
        });
        expect(res.status, `${item.method} ${item.path}`).toBe(404);
        expectSecurityHeaders(res);
        expect(await res.json()).toEqual({ error: "Not Found" });
      }

      // 2. Google IP 但 UA 不精确匹配 -> 拦截 404
      const wrongUa = await fetch(`http://127.0.0.1:${server.port}/.well-known/oauth-authorization-server`, {
        headers: { "CF-Connecting-IP": "192.178.6.10", "User-Agent": "Googlebot/2.1" },
      });
      expect(wrongUa.status).toBe(404);
      expect(await wrongUa.json()).toEqual({ error: "Not Found" });

      // 3. 公网静态图标路径回极简 404，但不计入 ingressBlockedCount
      const iconRes = await fetch(`http://127.0.0.1:${server.port}/favicon.ico`, {
        headers: { "CF-Connecting-IP": "203.0.113.88", "User-Agent": "Mozilla/5.0" },
      });
      expect(iconRes.status).toBe(404);
      expectSecurityHeaders(iconRes);
      expect(await iconRes.json()).toEqual({ error: "Not Found" });

      // 检查面板状态：前 5 次门禁拦截计入，静态图标不计入
      const status1 = (await (await fetch(`${server.panelUrl}/api/status`)).json()) as {
        security: { ingressMode: string; ingressBlockedCount: number };
      };
      expect(status1.security.ingressMode).toBe("google");
      expect(status1.security.ingressBlockedCount).toBe(5);

      // 4. Google IP + 精确 UA 放行：/.well-known/* (Google)、/mcp (Google)、/oauth/register (OpenAuth)
      const wellKnownOk = await fetch(`http://127.0.0.1:${server.port}/.well-known/oauth-authorization-server`, {
        headers: { "CF-Connecting-IP": "192.178.6.10", "User-Agent": "Google" },
      });
      expect(wellKnownOk.status).toBe(200);

      const mcpGoogle = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "HEAD",
        headers: { "CF-Connecting-IP": "108.177.10.20", "User-Agent": "Google" },
      });
      // 过门禁后进入鉴权，未带凭据返回 401（而非 404）
      expect(mcpGoogle.status).toBe(401);

      const regGoogle = await fetch(`http://127.0.0.1:${server.port}/oauth/register`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.10.20",
          "User-Agent": "OpenAuth",
          "Content-Type": "application/json",
        },
        body: JSON.stringify({ redirect_uris: ["https://example.com/cb"] }),
      });
      expect(regGoogle.status).toBe(201);

      // 5. 本机直连（无代理头）始终放行，包含静态图标
      const localIcon = await fetch(`http://127.0.0.1:${server.port}/favicon.ico`);
      expect(localIcon.status).toBe(200);

      // 6. 门禁拦截记为 DEBUG 日志且严守脱敏红线
      const stderr = server.stderrText();
      expect(stderr).toContain("[DEBUG] [ingress.block]");
      expect(stderr).not.toContain("t02-ingress-token");
      expect(stderr.toLowerCase()).not.toContain("authorization");
      expect(stderr.toLowerCase()).not.toContain("x-nexus-probe");
    } finally {
      await server.stop();
    }
  }, 20_000);

  it("面板免重启热切换 ingressMode（google <-> any）并写回 config.json", async () => {
    const server = await startServer({
      token: "t02-switch-token",
      env: { NEXUS_GOOGLE_CIDR_URL: "off" },
    });
    try {
      // 默认 google 模式下，非 Google 公网请求被拦 404
      const before = await fetch(`http://127.0.0.1:${server.port}/.well-known/oauth-authorization-server`, {
        headers: { "CF-Connecting-IP": "203.0.113.77", "User-Agent": "ChatGPT" },
      });
      expect(before.status).toBe(404);

      // 通过面板 POST /api/settings 热切换到 any
      const saveRes = await fetch(`${server.panelUrl}/api/settings`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: server.panelUrl },
        body: JSON.stringify({ ingressMode: "any" }),
      });
      expect(saveRes.status).toBe(200);
      const saved = (await saveRes.json()) as {
        security: { ingressMode: string };
        settings: { ingressMode: string };
      };
      expect(saved.security.ingressMode).toBe("any");
      expect(saved.settings.ingressMode).toBe("any");

      // 已写回 config.json
      const disk = JSON.parse(readFileSync(server.configPath, "utf8")) as { ingressMode?: string };
      expect(disk.ingressMode).toBe("any");

      // 切换后立即生效，非 Google 公网请求放行返回 200
      const after = await fetch(`http://127.0.0.1:${server.port}/.well-known/oauth-authorization-server`, {
        headers: { "CF-Connecting-IP": "203.0.113.77", "User-Agent": "ChatGPT" },
      });
      expect(after.status).toBe(200);

      // 面板页面包含入口门禁控件与拦截计数容器
      const html = await (await fetch(server.panelUrl)).text();
      expect(html).toContain("set-ingress-mode");
      expect(html).toContain("ingress-blocked");
    } finally {
      await server.stop();
    }
  }, 20_000);
});

async function runPublicOAuthPairing(
  port: number,
  approvalToken: string,
  clientName: string,
): Promise<{ clientId: string; clientSecret: string; accessToken: string; refreshToken: string }> {
  const redirectUri = "https://gemini.google.com/oauth/callback";
  const verifier = "v".repeat(48) + crypto.randomBytes(8).toString("hex");
  const challenge = crypto.createHash("sha256").update(verifier).digest("base64url");

  // 1. 动态注册（Google IP + OpenAuth UA）
  const regRes = await fetch(`http://127.0.0.1:${port}/oauth/register`, {
    method: "POST",
    headers: {
      "CF-Connecting-IP": "108.177.10.20",
      "User-Agent": "OpenAuth",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      client_name: clientName,
      redirect_uris: [redirectUri],
      token_endpoint_auth_method: "client_secret_post",
    }),
  });
  expect(regRes.status, "register").toBe(201);
  const reg = (await regRes.json()) as { client_id: string; client_secret: string };

  // 2. 用户个人公网 IP（非 Google IP）打开授权页并提交表单（带 Origin: null）
  const authUrl = new URL(`http://127.0.0.1:${port}/oauth/authorize`);
  authUrl.searchParams.set("client_id", reg.client_id);
  authUrl.searchParams.set("redirect_uri", redirectUri);
  authUrl.searchParams.set("response_type", "code");
  authUrl.searchParams.set("code_challenge", challenge);
  authUrl.searchParams.set("code_challenge_method", "S256");
  authUrl.searchParams.set("state", "st-1");

  const getRes = await fetch(authUrl, {
    headers: { "CF-Connecting-IP": "203.0.113.99", "User-Agent": "Mozilla/5.0" },
  });
  expect(getRes.status, "authorize GET").toBe(200);

  const form = new URLSearchParams({
    client_id: reg.client_id,
    redirect_uri: redirectUri,
    response_type: "code",
    code_challenge: challenge,
    code_challenge_method: "S256",
    state: "st-1",
    action: "approve",
    approval_token: approvalToken,
  });
  const postRes = await fetch(`http://127.0.0.1:${port}/oauth/authorize`, {
    method: "POST",
    redirect: "manual",
    headers: {
      "CF-Connecting-IP": "203.0.113.99",
      "User-Agent": "Mozilla/5.0",
      Origin: "null",
      "Content-Type": "application/x-www-form-urlencoded",
    },
    body: form.toString(),
  });
  expect(postRes.status, "authorize POST").toBe(302);
  const location = postRes.headers.get("location") ?? "";
  const code = new URL(location).searchParams.get("code") ?? "";
  expect(code).toBeTruthy();

  // 3. Google 后端用授权码换令牌（Google IP + OpenAuth UA）
  const tokRes = await fetch(`http://127.0.0.1:${port}/oauth/token`, {
    method: "POST",
    headers: {
      "CF-Connecting-IP": "192.178.6.10",
      "User-Agent": "OpenAuth",
      "Content-Type": "application/x-www-form-urlencoded",
    },
    body: new URLSearchParams({
      grant_type: "authorization_code",
      code,
      redirect_uri: redirectUri,
      client_id: reg.client_id,
      client_secret: reg.client_secret,
      code_verifier: verifier,
    }).toString(),
  });
  expect(tokRes.status, "token exchange").toBe(200);
  const tok = (await tokRes.json()) as { access_token: string; refresh_token: string };
  return {
    clientId: reg.client_id,
    clientSecret: reg.client_secret,
    accessToken: tok.access_token,
    refreshToken: tok.refresh_token,
  };
}

describe("Ticket 03: 配对锁自动锁定与面板 5 分钟限时配对窗口", () => {
  it("首次 0 连接器自动放行 -> 签发令牌后自动上锁 -> 锁定态 /oauth/register 与 /oauth/authorize 回 404 -> 已配对刷新不受影响 -> 面板开窗/配对重锁/手动锁/到期自动锁", async () => {
    const token = "t03-pairing-secret";
    const server = await startServer({
      token,
      logLevel: "debug",
      env: { NEXUS_PAIRING_WINDOW_MS: "400" },
    });
    try {
      // 1. 初始 0 已授权连接器：自动开放态
      const s0 = (await (await fetch(`${server.panelUrl}/api/status`)).json()) as {
        security: { locked: boolean; openUntil: number | null; authorizedClients: number };
      };
      expect(s0.security.locked).toBe(false);
      expect(s0.security.openUntil).toBeNull();
      expect(s0.security.authorizedClients).toBe(0);

      // 2. 首次公网配对成功，签发令牌后立即自动上锁
      const first = await runPublicOAuthPairing(server.port, token, "Gemini-1");
      const s1 = (await (await fetch(`${server.panelUrl}/api/status`)).json()) as {
        security: { locked: boolean; openUntil: number | null; authorizedClients: number };
      };
      expect(s1.security.locked).toBe(true);
      expect(s1.security.openUntil).toBeNull();
      expect(s1.security.authorizedClients).toBe(1);

      // 3. 锁定态：公网 /oauth/register（即使 Google IP + OpenAuth）与 /oauth/authorize 均回极简 404
      const lockedReg = await fetch(`http://127.0.0.1:${server.port}/oauth/register`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.10.20",
          "User-Agent": "OpenAuth",
          "Content-Type": "application/json",
        },
        body: JSON.stringify({ redirect_uris: ["https://example.com/cb"] }),
      });
      expect(lockedReg.status).toBe(404);
      expectSecurityHeaders(lockedReg);
      expect(await lockedReg.json()).toEqual({ error: "Not Found" });

      const lockedAuth = await fetch(`http://127.0.0.1:${server.port}/oauth/authorize`, {
        headers: { "CF-Connecting-IP": "203.0.113.99", "User-Agent": "Mozilla/5.0" },
      });
      expect(lockedAuth.status).toBe(404);
      expectSecurityHeaders(lockedAuth);
      expect(await lockedAuth.json()).toEqual({ error: "Not Found" });

      // 4. 锁定态下，已配对连接器刷新令牌与访问 /mcp 不受影响
      const refreshRes = await fetch(`http://127.0.0.1:${server.port}/oauth/token`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "192.178.6.10",
          "User-Agent": "OpenAuth",
          "Content-Type": "application/x-www-form-urlencoded",
        },
        body: new URLSearchParams({
          grant_type: "refresh_token",
          refresh_token: first.refreshToken,
          client_id: first.clientId,
          client_secret: first.clientSecret,
        }).toString(),
      });
      expect(refreshRes.status).toBe(200);

      // 5. 跨站调用 POST /api/pairing/open 被 blockUnsafeWrite 拒绝 (403)
      const crossSite = await fetch(`${server.panelUrl}/api/pairing/open`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: "https://evil.example" },
        body: "{}",
      });
      expect(crossSite.status).toBe(403);

      // 6. 面板开启限时配对窗口 -> 允许第二个连接器公网配对 -> 完成后自动重新上锁
      const openRes = await fetch(`${server.panelUrl}/api/pairing/open`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: server.panelUrl },
        body: "{}",
      });
      expect(openRes.status).toBe(200);
      const openData = (await openRes.json()) as {
        openUntil: number | null;
        security: { locked: boolean; openUntil: number | null };
      };
      expect(typeof openData.openUntil).toBe("number");
      expect(openData.security.locked).toBe(false);

      await runPublicOAuthPairing(server.port, token, "Gemini-2");
      const s2 = (await (await fetch(`${server.panelUrl}/api/status`)).json()) as {
        security: { locked: boolean; openUntil: number | null; authorizedClients: number };
      };
      expect(s2.security.locked).toBe(true);
      expect(s2.security.openUntil).toBeNull();
      expect(s2.security.authorizedClients).toBe(2);

      // 7. 再次开窗后手动锁定
      await fetch(`${server.panelUrl}/api/pairing/open`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: server.panelUrl },
        body: "{}",
      });
      const lockRes = await fetch(`${server.panelUrl}/api/pairing/lock`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: server.panelUrl },
        body: "{}",
      });
      expect(lockRes.status).toBe(200);
      const lockedData = (await lockRes.json()) as {
        security: { locked: boolean; openUntil: number | null };
      };
      expect(lockedData.security.locked).toBe(true);
      expect(lockedData.security.openUntil).toBeNull();

      // 8. 开窗后等待超过 400ms 窗口到期 -> 自动恢复锁定态
      await fetch(`${server.panelUrl}/api/pairing/open`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: server.panelUrl },
        body: "{}",
      });
      await new Promise((r) => setTimeout(r, 500));
      const s3 = (await (await fetch(`${server.panelUrl}/api/status`)).json()) as {
        security: { locked: boolean; openUntil: number | null };
      };
      expect(s3.security.locked).toBe(true);
      expect(s3.security.openUntil).toBeNull();

      // 9. 面板页面含配对锁展示与按钮，且日志含 DEBUG pairing.block
      const html = await (await fetch(server.panelUrl)).text();
      expect(html).toContain("pairing-status");
      expect(html).toContain("pairing-open");
      expect(html).toContain("pairing-lock");
      expect(server.stderrText()).toContain("[DEBUG] [pairing.block]");
    } finally {
      await server.stop();
    }
  }, 20_000);
});

describe("Ticket 04: OAuth 注册限速、活跃连接器淘汰保护与面板一键吊销全部授权", () => {
  it("/oauth/register 按来源 IP 每分钟 10 次限速（第 11 次回 429），不连坐其他 IP 与 /mcp", async () => {
    const server = await startServer({ token: "t04-ratelimit-token" });
    try {
      for (let i = 0; i < 10; i += 1) {
        const res = await fetch(`http://127.0.0.1:${server.port}/oauth/register`, {
          method: "POST",
          headers: {
            "CF-Connecting-IP": "108.177.10.20",
            "User-Agent": "OpenAuth",
            "Content-Type": "application/json",
          },
          body: JSON.stringify({ redirect_uris: ["https://example.com/cb"], client_name: `c-${i}` }),
        });
        expect(res.status, `register #${i + 1}`).toBe(201);
      }

      // 同一 IP 第 11 次触发 429
      const limited = await fetch(`http://127.0.0.1:${server.port}/oauth/register`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.10.20",
          "User-Agent": "OpenAuth",
          "Content-Type": "application/json",
        },
        body: JSON.stringify({ redirect_uris: ["https://example.com/cb"] }),
      });
      expect(limited.status).toBe(429);

      // 不同 Google IP 不受影响
      const otherIp = await fetch(`http://127.0.0.1:${server.port}/oauth/register`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "192.178.6.10",
          "User-Agent": "OpenAuth",
          "Content-Type": "application/json",
        },
        body: JSON.stringify({ redirect_uris: ["https://example.com/cb"] }),
      });
      expect(otherIp.status).toBe(201);

      // 同 IP 访问 /mcp 不受注册限速影响（正常走鉴权）
      const mcpRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.10.20",
          "User-Agent": "Google",
          Authorization: "Bearer t04-ratelimit-token",
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          method: "initialize",
          params: {
            protocolVersion: "2025-03-26",
            capabilities: {},
            clientInfo: { name: "t04", version: "0.1.0" },
          },
        }),
      });
      expect(mcpRes.status).toBe(200);
    } finally {
      await server.stop();
    }
  }, 20_000);

  it("容量满时优先淘汰僵尸注册记录，绝不淘汰持有活跃令牌的已授权连接器；全为活跃连接器时回 429", async () => {
    const token = "t04-evict-token";
    const server = await startServer({
      token,
      env: { NEXUS_OAUTH_MAX_CLIENTS: "2" },
    });
    try {
      // 1. 首个已授权活跃连接器（占 1/2）
      const active1 = await runPublicOAuthPairing(server.port, token, "Active-1");

      // 开配对窗以便继续注册
      await fetch(`${server.panelUrl}/api/pairing/open`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: server.panelUrl },
        body: "{}",
      });

      // 2. 注册一个未授权的僵尸连接器（占 2/2）
      const zombieRes = await fetch(`http://127.0.0.1:${server.port}/oauth/register`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.10.21",
          "User-Agent": "OpenAuth",
          "Content-Type": "application/json",
        },
        body: JSON.stringify({ redirect_uris: ["https://example.com/cb"], client_name: "Zombie" }),
      });
      expect(zombieRes.status).toBe(201);

      // 3. 再配对第二个活跃连接器：应淘汰 Zombie 而保留 Active-1
      const active2 = await runPublicOAuthPairing(server.port, token, "Active-2");

      // Active-1 的访问令牌仍然有效
      const check1 = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.10.20",
          "User-Agent": "Google",
          Authorization: `Bearer ${active1.accessToken}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          method: "initialize",
          params: {
            protocolVersion: "2025-03-26",
            capabilities: {},
            clientInfo: { name: "c1", version: "0.1.0" },
          },
        }),
      });
      expect(check1.status).toBe(200);

      // 4. 此时 2/2 均为活跃连接器：再开窗尝试新注册应返回 429，且 active1/active2 均未被淘汰
      await fetch(`${server.panelUrl}/api/pairing/open`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: server.panelUrl },
        body: "{}",
      });
      const fullRes = await fetch(`http://127.0.0.1:${server.port}/oauth/register`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.10.22",
          "User-Agent": "OpenAuth",
          "Content-Type": "application/json",
        },
        body: JSON.stringify({ redirect_uris: ["https://example.com/cb"], client_name: "Overflow" }),
      });
      expect(fullRes.status).toBe(429);

      // active2 仍有效
      const check2 = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.10.20",
          "User-Agent": "Google",
          Authorization: `Bearer ${active2.accessToken}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: 2,
          method: "initialize",
          params: {
            protocolVersion: "2025-03-26",
            capabilities: {},
            clientInfo: { name: "c2", version: "0.1.0" },
          },
        }),
      });
      expect(check2.status).toBe(200);
    } finally {
      await server.stop();
    }
  }, 20_000);

  it("POST /api/oauth/revoke-all 立即清空全部令牌、待兑换授权码、活跃与持久化会话，并重置配对锁", async () => {
    const token = "t04-revoke-token";
    const server = await startServer({ token });
    try {
      // 1. 完成首次配对并建立活跃 MCP 会话
      const paired = await runPublicOAuthPairing(server.port, token, "Gemini-Revoke");
      const initRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${paired.accessToken}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          method: "initialize",
          params: {
            protocolVersion: "2025-03-26",
            capabilities: {},
            clientInfo: { name: "revoke-test", version: "0.1.0" },
          },
        }),
      });
      expect(initRes.status).toBe(200);
      const sid = initRes.headers.get("mcp-session-id") ?? "";
      expect(sid).toBeTruthy();

      // 2. 生成一个未兑换的待兑换授权码（本机直连不受配对锁限）
      const verifier = "z".repeat(48);
      const challenge = crypto.createHash("sha256").update(verifier).digest("base64url");
      const approveRes = await fetch(`http://127.0.0.1:${server.port}/oauth/authorize`, {
        method: "POST",
        redirect: "manual",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({
          client_id: paired.clientId,
          redirect_uri: "https://gemini.google.com/oauth/callback",
          response_type: "code",
          code_challenge: challenge,
          code_challenge_method: "S256",
          action: "approve",
          approval_token: token,
        }).toString(),
      });
      expect(approveRes.status).toBe(302);
      const pendingCode = new URL(approveRes.headers.get("location") ?? "").searchParams.get("code") ?? "";
      expect(pendingCode).toBeTruthy();

      // 3. 跨站调用被 blockUnsafeWrite 拒绝
      const crossSite = await fetch(`${server.panelUrl}/api/oauth/revoke-all`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: "https://evil.example" },
        body: "{}",
      });
      expect(crossSite.status).toBe(403);

      // 4. 面板一键吊销全部授权
      const revokeRes = await fetch(`${server.panelUrl}/api/oauth/revoke-all`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: server.panelUrl },
        body: "{}",
      });
      expect(revokeRes.status).toBe(200);
      const revokedData = (await revokeRes.json()) as {
        service: { sessions: number };
        security: { locked: boolean; authorizedClients: number };
      };
      expect(revokedData.service.sessions).toBe(0);
      expect(revokedData.security.authorizedClients).toBe(0);
      expect(revokedData.security.locked).toBe(false);

      // 5. 原 OAuth 访问令牌立即 401
      const oldTokRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${paired.accessToken}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" }),
      });
      expect(oldTokRes.status).toBe(401);

      // 6. 旧 Mcp-Session-Id（即使用静态令牌）无法恢复，返回 404
      const oldSidRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Mcp-Session-Id": sid,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({ jsonrpc: "2.0", id: 3, method: "tools/list" }),
      });
      expect(oldSidRes.status).toBe(404);

      // 7. 未兑换授权码失效
      const codeRes = await fetch(`http://127.0.0.1:${server.port}/oauth/token`, {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({
          grant_type: "authorization_code",
          code: pendingCode,
          redirect_uri: "https://gemini.google.com/oauth/callback",
          client_id: paired.clientId,
          client_secret: paired.clientSecret,
          code_verifier: verifier,
        }).toString(),
      });
      expect(codeRes.status).toBe(401);

      // 8. 面板页面含二次确认吊销按钮
      const html = await (await fetch(server.panelUrl)).text();
      expect(html).toContain("oauth-revoke-all");
    } finally {
      await server.stop();
    }
  }, 20_000);
});

function rawMcpRequest(
  port: number,
  options: { method?: string; path?: string; headers?: Record<string, string>; body?: string },
): Promise<{ status: number; body: string }> {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port,
        path: options.path ?? "/mcp",
        method: options.method ?? "POST",
        headers: options.headers,
      },
      (res) => {
        let data = "";
        res.setEncoding("utf8");
        res.on("data", (chunk: string) => {
          data += chunk;
        });
        res.on("end", () => resolve({ status: res.statusCode ?? 0, body: data }));
      },
    );
    req.on("error", reject);
    if (options.body) req.write(options.body);
    req.end();
  });
}

describe("Ticket 05: /mcp 防爆破锁、Host/Origin 校验与日志降噪脱敏修复", () => {
  it("中间件顺序铁律：非 Google 公网扫描即使带非法 Host/Origin 也止步于极简 404，绝不提前泄露 403/429", async () => {
    const server = await startServer({
      token: "t05-order-token",
      tunnelUrl: "https://nexus.example.com",
    });
    try {
      const scanRes = await rawMcpRequest(server.port, {
        method: "POST",
        headers: {
          Host: "evil.example.com",
          Origin: "https://evil.example.com",
          "CF-Connecting-IP": "203.0.113.50",
          "User-Agent": "curl/8.0",
          Authorization: "Bearer wrong-tok",
          "Content-Type": "application/json",
        },
        body: "{}",
      });
      expect(scanRes.status).toBe(404);
      expect(JSON.parse(scanRes.body)).toEqual({ error: "Not Found" });
    } finally {
      await server.stop();
    }
  }, 20_000);

  it("/mcp 对 invalid_token 独立按 IP 滑动窗口锁定（超过 10 次后回 429），不误伤 missing_credentials 与其他 IP", async () => {
    const server = await startServer({
      token: "t05-brute-token",
      ingressMode: "any",
      logLevel: "debug",
    });
    try {
      // 1. 连续 15 次无凭据 HEAD /mcp 发现探测均返回 401，绝不触发 429
      for (let i = 0; i < 15; i += 1) {
        const probe = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
          method: "HEAD",
          headers: { "CF-Connecting-IP": "108.177.10.20", "User-Agent": "Google" },
        });
        expect(probe.status, `HEAD #${i + 1}`).toBe(401);
      }

      // 2. 同一 IP 连续 10 次 invalid_token -> 401；第 11 次触发锁定 -> 429
      for (let i = 0; i < 10; i += 1) {
        const bad = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
          method: "POST",
          headers: {
            "CF-Connecting-IP": "198.51.100.88",
            "CF-IPCountry": "SG",
            "CF-Ray": "ray-test-123",
            "User-Agent": "Attacker/1.0",
            Authorization: "Bearer wrong-guess-token",
            "Content-Type": "application/json",
          },
          body: "{}",
        });
        expect(bad.status, `invalid_token #${i + 1}`).toBe(401);
      }

      const lockedRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "198.51.100.88",
          Authorization: "Bearer wrong-guess-token",
          "Content-Type": "application/json",
        },
        body: "{}",
      });
      expect(lockedRes.status).toBe(429);

      // 3. 即使该 IP 处于 invalid_token 锁定期，无凭据 HEAD /mcp 与空 Authorization 头仍返回 401 而不被误锁
      const headWhileLocked = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "HEAD",
        headers: { "CF-Connecting-IP": "198.51.100.88" },
      });
      expect(headWhileLocked.status).toBe(401);

      const emptyAuthWhileLocked = await rawMcpRequest(server.port, {
        headers: {
          Host: `127.0.0.1:${server.port}`,
          "CF-Connecting-IP": "198.51.100.88",
          Authorization: "",
          "Content-Type": "application/json",
        },
        body: "{}",
      });
      expect(emptyAuthWhileLocked.status).toBe(401);

      // 4. 其他 IP 不受影响
      const otherIp = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "198.51.100.99",
          Authorization: "Bearer t05-brute-token",
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          method: "initialize",
          params: {
            protocolVersion: "2025-03-26",
            capabilities: {},
            clientInfo: { name: "ok", version: "0.1.0" },
          },
        }),
      });
      expect(otherIp.status).toBe(200);
    } finally {
      await server.stop();
    }
  }, 20_000);

  it("/mcp Host 与 Origin 校验（允许回环、tunnelUrl、tailscaleUrl 与动态同步域名，拒绝非法 Host、跨站/跨端口 Origin 与 Origin: null 返回 403）", async () => {
    const token = "t05-origin-token";
    const server = await startServer({
      token,
      tunnelUrl: "https://my-nexus.example.com",
      tailscaleUrl: "https://my-host.tail1234.ts.net",
      ingressMode: "any",
    });
    try {
      const initBody = JSON.stringify({
        jsonrpc: "2.0",
        id: 1,
        method: "initialize",
        params: {
          protocolVersion: "2025-03-26",
          capabilities: {},
          clientInfo: { name: "origin-test", version: "0.1.0" },
        },
      });

      // 1. 非法 Host -> 403
      const badHost = await rawMcpRequest(server.port, {
        headers: {
          Host: "attacker.example.org",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(badHost.status).toBe(403);

      // 2. 合法隧道 Host（不带 Origin）与 Tailscale Host/Origin -> 200
      const tunnelHostOk = await rawMcpRequest(server.port, {
        headers: {
          Host: "my-nexus.example.com",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(tunnelHostOk.status).toBe(200);

      const tailscaleOriginOk = await rawMcpRequest(server.port, {
        headers: {
          Host: "my-host.tail1234.ts.net",
          Origin: "https://my-host.tail1234.ts.net",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(tailscaleOriginOk.status).toBe(200);

      // 3. 合法隧道 Origin -> 200；隧道非默认端口跨源 Origin -> 403
      const tunnelOriginOk = await rawMcpRequest(server.port, {
        headers: {
          Host: "my-nexus.example.com",
          Origin: "https://my-nexus.example.com",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(tunnelOriginOk.status).toBe(200);

      const tunnelWrongPortOrigin = await rawMcpRequest(server.port, {
        headers: {
          Host: "my-nexus.example.com",
          Origin: "https://my-nexus.example.com:8443",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(tunnelWrongPortOrigin.status).toBe(403);

      // 4. 合法本机回环 Origin -> 200；本机不同端口跨源 Origin -> 403
      const localOriginOk = await rawMcpRequest(server.port, {
        headers: {
          Host: `127.0.0.1:${server.port}`,
          Origin: `http://127.0.0.1:${server.port}`,
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(localOriginOk.status).toBe(200);

      const localWrongPortOrigin = await rawMcpRequest(server.port, {
        headers: {
          Host: `127.0.0.1:${server.port}`,
          Origin: "http://127.0.0.1:9999",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(localWrongPortOrigin.status).toBe(403);

      // 5. Origin: null -> 403
      const nullOrigin = await rawMcpRequest(server.port, {
        headers: {
          Host: `127.0.0.1:${server.port}`,
          Origin: "null",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(nullOrigin.status).toBe(403);

      // 6. 跨站 Origin -> 403
      const crossOrigin = await rawMcpRequest(server.port, {
        headers: {
          Host: "my-nexus.example.com",
          Origin: "https://evil.example.com",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(crossOrigin.status).toBe(403);
    } finally {
      await server.stop();
    }
  }, 20_000);

  it("HEAD /mcp 无凭据探测降级 DEBUG，invalid_token 保持 WARN，且 debug 日志 cred=tok 不误吞 sid=", async () => {
    const token = "t05-log-secret-token";
    const server = await startServer({ token, logLevel: "debug", ingressMode: "any" });
    try {
      // 1. HEAD /mcp 无凭据 -> DEBUG auth.deny（不得为 WARN）
      const headRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "HEAD",
        headers: { "CF-Connecting-IP": "108.177.10.20", "User-Agent": "Google" },
      });
      expect(headRes.status).toBe(401);

      // 2. POST /mcp 错误令牌 -> WARN auth.deny（含来源元数据）
      const badRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "198.51.100.77",
          "CF-IPCountry": "TW",
          "CF-Ray": "ray-xyz-999",
          "User-Agent": "Scanner/2.0",
          Authorization: "Bearer totally-wrong-secret",
          "Content-Type": "application/json",
        },
        body: "{}",
      });
      expect(badRes.status).toBe(401);

      // 3. 合法 Bearer 初始化并带 sid 再发请求 -> http.req 应记录 cred=tok 且保留 sid=
      const initRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          method: "initialize",
          params: {
            protocolVersion: "2025-03-26",
            capabilities: {},
            clientInfo: { name: "log-test", version: "0.1.0" },
          },
        }),
      });
      expect(initRes.status).toBe(200);
      const sid = initRes.headers.get("mcp-session-id") ?? "";
      expect(sid).toBeTruthy();

      const listRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Mcp-Session-Id": sid,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" }),
      });
      await listRes.text();
      // 等 stderr 管道刷新
      await new Promise((r) => setTimeout(r, 30));

      const stderr = server.stderrText();
      // HEAD /mcp missing_credentials 降为 DEBUG
      expect(stderr).toContain("[DEBUG] [auth.deny] status=401 reason=missing_credentials method=HEAD");
      expect(stderr).not.toContain("[WARN] [auth.deny] status=401 reason=missing_credentials method=HEAD");
      // invalid_token 保持 WARN 并带脱敏来源元数据
      expect(stderr).toContain("[WARN] [auth.deny] status=401 reason=invalid_token method=POST");
      expect(stderr).toContain("ip=198.51.100.77");
      expect(stderr).toContain("country=TW");
      expect(stderr).toContain("ray=ray-xyz-999");
      // cred=tok 且 sid= 未被脱敏误吞
      expect(stderr).toContain(`cred=tok sid=${sid.slice(0, 8)}`);
      // 全量脱敏红线
      expect(stderr).not.toContain(token);
      expect(stderr).not.toContain("totally-wrong-secret");
      expect(stderr.toLowerCase()).not.toContain("authorization");
      expect(stderr.toLowerCase()).not.toContain("x-nexus-probe");
    } finally {
      await server.stop();
    }
  }, 20_000);

  it("McpService.setDynamicPublicUrls 动态同步临时隧道 URL 后即时放行对应 Host 与 Origin", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexus-dyn-url-"));
    const prevConfig = process.env.NEXUS_MCP_CONFIG;
    const prevCidr = process.env.NEXUS_GOOGLE_CIDR_URL;
    process.env.NEXUS_MCP_CONFIG = path.join(dir, "config.json");
    process.env.NEXUS_GOOGLE_CIDR_URL = "off";

    const port = await freePort();
    const token = "t05-dyn-token";
    const service = createMcpService({
      root: projectRoot,
      transport: "http",
      port,
      panelPort: port + 1,
      token,
      shell: "auto",
      maxOutputBytes: 64 * 1024,
      defaultTimeoutMs: 30_000,
      logLevel: "error",
      ingressMode: "any",
      commandPolicy: { allow: [], deny: [], onUnmatched: "deny" },
    });
    await service.start();
    try {
      const initBody = JSON.stringify({
        jsonrpc: "2.0",
        id: 1,
        method: "initialize",
        params: {
          protocolVersion: "2025-03-26",
          capabilities: {},
          clientInfo: { name: "dyn-test", version: "0.1.0" },
        },
      });

      // 同步前临时隧道域名被拒 403
      const before = await rawMcpRequest(service.port(), {
        headers: {
          Host: "demo-123.trycloudflare.com",
          Origin: "https://demo-123.trycloudflare.com",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(before.status).toBe(403);

      // 同步后立即放行 200
      service.setDynamicPublicUrls(["https://demo-123.trycloudflare.com"]);
      const after = await rawMcpRequest(service.port(), {
        headers: {
          Host: "demo-123.trycloudflare.com",
          Origin: "https://demo-123.trycloudflare.com",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: initBody,
      });
      expect(after.status).toBe(200);
    } finally {
      await service.stop();
      if (prevConfig === undefined) delete process.env.NEXUS_MCP_CONFIG;
      else process.env.NEXUS_MCP_CONFIG = prevConfig;
      if (prevCidr === undefined) delete process.env.NEXUS_GOOGLE_CIDR_URL;
      else process.env.NEXUS_GOOGLE_CIDR_URL = prevCidr;
      rmSync(dir, { recursive: true, force: true });
    }
  }, 20_000);

  it("兼容 Gemini 后端无凭据 DELETE /mcp 清理真实会话（返回 200 立即释放），未知 sid 回 401 降级 DEBUG，错误令牌回 401 保持 WARN", async () => {
    const token = "t05-delete-session-token";
    const server = await startServer({ token, logLevel: "debug" });
    try {
      // 1. 合法鉴权初始化会话
      const initRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          "CF-Connecting-IP": "108.177.68.198",
          "User-Agent": "Google",
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          method: "initialize",
          params: {
            protocolVersion: "2025-03-26",
            capabilities: {},
            clientInfo: { name: "gemini-cleanup", version: "0.1.0" },
          },
        }),
      });
      expect(initRes.status).toBe(200);
      const sid = initRes.headers.get("mcp-session-id") ?? "";
      expect(sid).toBeTruthy();
      await initRes.text();

      // 2. 未知 sid 的无凭据 DELETE -> 仍返回 401
      const unknownDel = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "DELETE",
        headers: {
          "CF-Connecting-IP": "108.177.68.198",
          "User-Agent": "Google",
          "Mcp-Session-Id": "00000000-0000-0000-0000-000000000000",
        },
      });
      expect(unknownDel.status).toBe(401);

      // 3. 携带错误 Authorization 头的 DELETE（即使 sid 真实）-> 仍返回 401
      const wrongTokDel = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "DELETE",
        headers: {
          "CF-Connecting-IP": "108.177.68.198",
          "User-Agent": "Google",
          Authorization: "Bearer wrong-token",
          "Mcp-Session-Id": sid,
        },
      });
      expect(wrongTokDel.status).toBe(401);

      // 4. Google 后端无凭据 DELETE 携带真实 sid -> 200 立即释放会话
      const delRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "DELETE",
        headers: {
          "CF-Connecting-IP": "108.177.68.198",
          "User-Agent": "Google",
          "Mcp-Session-Id": sid,
        },
      });
      expect(delRes.status).toBe(200);
      expectSecurityHeaders(delRes);

      // 5. 面板会话数立刻归零，且旧 sid 不可复用（返回 404）
      const status = (await (await fetch(`${server.panelUrl}/api/status`)).json()) as {
        service: { sessions: number };
      };
      expect(status.service.sessions).toBe(0);

      const reuseRes = await fetch(`http://127.0.0.1:${server.port}/mcp`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Mcp-Session-Id": sid,
          "Content-Type": "application/json",
          Accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" }),
      });
      expect(reuseRes.status).toBe(404);

      // 6. 未知 sid 的无凭据 DELETE 降级 DEBUG（不刷 WARN），错误令牌 DELETE 保持 WARN
      const stderr = server.stderrText();
      expect(stderr).toContain("[DEBUG] [auth.deny] status=401 reason=missing_credentials method=DELETE");
      expect(stderr).not.toContain("[WARN] [auth.deny] status=401 reason=missing_credentials method=DELETE");
      expect(stderr).toContain("[WARN] [auth.deny] status=401 reason=invalid_token method=DELETE");
    } finally {
      await server.stop();
    }
  }, 20_000);
});
