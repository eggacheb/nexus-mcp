import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { OAuthProvider } from "../src/oauth.js";
import { freePort } from "./support/server.js";

const APPROVAL = "nexus-test-token";
const REDIRECT = "https://gemini.example.com/oauth/callback";

let server: http.Server;
let base: string;
let provider: OAuthProvider;
let tmpDir: string;
let nowMs: number;

function pkce() {
  const verifier = crypto.randomBytes(32).toString("base64url");
  const challenge = crypto.createHash("sha256").update(verifier).digest("base64url");
  return { verifier, challenge };
}

async function register(body: Record<string, unknown> = {}) {
  const res = await fetch(`${base}/oauth/register`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ redirect_uris: [REDIRECT], client_name: "Gemini", ...body }),
  });
  return { status: res.status, json: (await res.json()) as Record<string, any> };
}

async function approve(clientId: string, challenge: string, token = APPROVAL, action = "approve") {
  const form = new URLSearchParams({
    client_id: clientId,
    redirect_uri: REDIRECT,
    response_type: "code",
    state: "xyz",
    code_challenge: challenge,
    code_challenge_method: "S256",
    approval_token: token,
    action,
  });
  return fetch(`${base}/oauth/authorize`, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: form.toString(),
    redirect: "manual",
  });
}

async function tokenRequest(params: Record<string, string>, basic?: string) {
  const headers: Record<string, string> = { "Content-Type": "application/x-www-form-urlencoded" };
  if (basic) headers.Authorization = `Basic ${basic}`;
  const res = await fetch(`${base}/oauth/token`, {
    method: "POST",
    headers,
    body: new URLSearchParams(params).toString(),
  });
  return { status: res.status, json: (await res.json()) as Record<string, any> };
}

beforeEach(async () => {
  tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "nexus-oauth-"));
  nowMs = Date.now();
  provider = new OAuthProvider({
    approvalSecret: APPROVAL,
    publicBaseUrl: () => base,
    storePath: path.join(tmpDir, "oauth-store.json"),
    now: () => nowMs,
  });
  server = http.createServer(async (req, res) => {
    const url = new URL(req.url ?? "/", base);
    const handled = await provider.handle(req, res, url.pathname, url);
    if (!handled) {
      res.writeHead(404);
      res.end();
    }
  });
  let port = 0;
  for (let attempt = 0; attempt < 5; attempt += 1) {
    const candidate = await freePort();
    try {
      await new Promise<void>((resolve, reject) => {
        server.once("error", reject);
        server.listen(candidate, "127.0.0.1", () => {
          server.off("error", reject);
          resolve();
        });
      });
      const addr = server.address();
      port = typeof addr === "object" && addr && typeof addr.port === "number" ? addr.port : 0;
      if (port > 0) break;
      await new Promise<void>((resolve) => server.close(() => resolve()));
    } catch {
      // 并发抢占时重取一个避开 bad ports 的空闲端口
    }
  }
  if (port <= 0) throw new Error("无法为 OAuth 测试分配有效的本机临时端口");
  base = `http://127.0.0.1:${port}`;
});

afterEach(async () => {
  await new Promise<void>((resolve) => {
    server.close(() => resolve());
    server.closeAllConnections?.();
  });
  fs.rmSync(tmpDir, { recursive: true, force: true });
});

describe("OAuth provider", () => {
  it("提供 RFC 9728 资源元数据与 RFC 8414 授权服务器元数据", async () => {
    const pr = (await (await fetch(`${base}/.well-known/oauth-protected-resource`)).json()) as Record<string, any>;
    expect(pr.resource).toBe(`${base}/mcp`);
    expect(pr.authorization_servers).toEqual([base]);
    expect(pr.scopes_supported).toEqual(["mcp"]);

    // 带路径后缀的形式也服务（RFC 9728 资源路径推导）
    const prSuffix = (await (await fetch(`${base}/.well-known/oauth-protected-resource/mcp`)).json()) as Record<string, any>;
    expect(prSuffix.resource).toBe(`${base}/mcp`);

    const as = (await (await fetch(`${base}/.well-known/oauth-authorization-server`)).json()) as Record<string, any>;
    expect(as.issuer).toBe(base);
    expect(as.authorization_endpoint).toBe(`${base}/oauth/authorize`);
    expect(as.token_endpoint).toBe(`${base}/oauth/token`);
    expect(as.registration_endpoint).toBe(`${base}/oauth/register`);
    expect(as.code_challenge_methods_supported).toEqual(["S256"]);
    expect(as.grant_types_supported).toEqual(["authorization_code", "refresh_token"]);
  });

  it("动态注册 + PKCE 换令牌 + refresh 轮换（机密客户端）", async () => {
    const reg = await register();
    expect(reg.status).toBe(201);
    expect(reg.json.client_id).toBeTruthy();
    expect(reg.json.client_secret).toBeTruthy();
    expect(reg.json.redirect_uris).toEqual([REDIRECT]);

    const { verifier, challenge } = pkce();
    const authRes = await approve(reg.json.client_id as string, challenge);
    expect(authRes.status).toBe(302);
    const loc = new URL(authRes.headers.get("location") as string);
    expect(loc.origin + loc.pathname).toBe(REDIRECT);
    expect(loc.searchParams.get("state")).toBe("xyz");
    const code = loc.searchParams.get("code") as string;

    const basic = Buffer.from(`${reg.json.client_id}:${reg.json.client_secret}`).toString("base64");
    const tok = await tokenRequest(
      { grant_type: "authorization_code", code, redirect_uri: REDIRECT, code_verifier: verifier },
      basic,
    );
    expect(tok.status).toBe(200);
    expect(tok.json.token_type).toBe("Bearer");
    expect(tok.json.refresh_token).toBeTruthy();
    expect(provider.validateAccessToken(tok.json.access_token as string)).toBe(true);

    // 授权码一次性：重放被拒
    const replay = await tokenRequest(
      { grant_type: "authorization_code", code, redirect_uri: REDIRECT, code_verifier: verifier },
      basic,
    );
    expect(replay.json.error).toBe("invalid_grant");

    // refresh 轮换：旧 token 换新后在 30 秒宽限期内幂等返回同一组新令牌，超过 30 秒后失效
    const refreshed = await tokenRequest(
      { grant_type: "refresh_token", refresh_token: tok.json.refresh_token as string },
      basic,
    );
    expect(refreshed.status).toBe(200);
    expect(refreshed.json.refresh_token).not.toBe(tok.json.refresh_token);
    nowMs += 31_000;
    const reuse = await tokenRequest(
      { grant_type: "refresh_token", refresh_token: tok.json.refresh_token as string },
      basic,
    );
    expect(reuse.status).toBe(400);
    expect(reuse.json.error).toBe("invalid_grant");
  });

  it("接受 Gemini 应用连接器的真实注册负载（6 个重定向 URI + client_secret_post）", async () => {
    const id = "user_bound_custom-mcp-1234567890-nexus";
    const hosts = [
      "oauth-redirect-sandbox.googleusercontent.com",
      "oauth-redirect-test.googleusercontent.com",
      "oauth-redirect.googleusercontent.com",
    ];
    const redirectUris = hosts.flatMap((h) => [`https://${h}/r/${id}`, `https://${h}/a/${id}`]);
    const res = await fetch(`${base}/oauth/register`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        client_name: "Google",
        redirect_uris: redirectUris,
        response_types: ["code"],
        grant_types: ["authorization_code", "refresh_token"],
        token_endpoint_auth_method: "client_secret_post",
      }),
    });
    expect(res.status).toBe(201);
    const json = (await res.json()) as Record<string, any>;
    expect(json.redirect_uris).toHaveLength(6);
    expect(json.client_secret).toBeTruthy();

    const { verifier, challenge } = pkce();
    const form = new URLSearchParams({
      client_id: json.client_id as string,
      redirect_uri: redirectUris[2] as string,
      response_type: "code",
      state: "g",
      code_challenge: challenge,
      code_challenge_method: "S256",
      approval_token: APPROVAL,
      action: "approve",
    });
    const auth = await fetch(`${base}/oauth/authorize`, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: form.toString(),
      redirect: "manual",
    });
    const code = new URL(auth.headers.get("location") as string).searchParams.get("code") as string;
    const tok = await tokenRequest({
      grant_type: "authorization_code",
      code,
      redirect_uri: redirectUris[2] as string,
      code_verifier: verifier,
      client_id: json.client_id as string,
      client_secret: json.client_secret as string,
    });
    expect(tok.status).toBe(200);
  });

  it("超过 10 个重定向 URI 注册被拒", async () => {
    const uris: string[] = [];
    for (let i = 0; i < 11; i += 1) uris.push(`https://cb${i}.example.com/callback`);
    const res = await register({ redirect_uris: uris });
    expect(res.status).toBe(400);
    expect(res.json.error).toBe("invalid_redirect_uri");
  });

  it("支持公开客户端（token_endpoint_auth_method=none）", async () => {
    const reg = await register({ token_endpoint_auth_method: "none" });
    expect(reg.json.client_secret).toBeUndefined();
    const { verifier, challenge } = pkce();
    const code = new URL(
      (await approve(reg.json.client_id as string, challenge)).headers.get("location") as string,
    ).searchParams.get("code") as string;
    const tok = await tokenRequest({
      grant_type: "authorization_code",
      code,
      redirect_uri: REDIRECT,
      code_verifier: verifier,
      client_id: reg.json.client_id as string,
    });
    expect(tok.status).toBe(200);
  });

  it("授权请求缺 PKCE 或方法不对时拒绝", async () => {
    const reg = await register();

    const noChallenge = await fetch(
      `${base}/oauth/authorize?client_id=${reg.json.client_id}&redirect_uri=${encodeURIComponent(REDIRECT)}&response_type=code`,
    );
    expect(noChallenge.status).toBe(400);
    const body = (await noChallenge.text()) as string;
    expect(body).toContain("S256");

    const wrongMethod = await fetch(
      `${base}/oauth/authorize?client_id=${reg.json.client_id}&redirect_uri=${encodeURIComponent(REDIRECT)}&response_type=code&code_challenge=abc&code_challenge_method=plain`,
    );
    expect(wrongMethod.status).toBe(400);

    // RFC 7636：challenge 形状不对（长度或字符集）同样拒绝
    const malformed = await fetch(
      `${base}/oauth/authorize?client_id=${reg.json.client_id}&redirect_uri=${encodeURIComponent(REDIRECT)}&response_type=code&code_challenge=${"~".repeat(20)}&code_challenge_method=S256`,
    );
    expect(malformed.status).toBe(400);
  });

  it("授权页不输入正确的本地令牌不放行", async () => {
    const reg = await register();
    const { challenge } = pkce();
    const wrong = await approve(reg.json.client_id as string, challenge, "wrong-token");
    expect(wrong.status).toBe(401);
    expect(wrong.headers.get("location")).toBeNull();

    const empty = await approve(reg.json.client_id as string, challenge, "");
    expect(empty.status).toBe(401);
  });

  it("拒绝授权时回 access_denied", async () => {
    const reg = await register();
    const res = await approve(reg.json.client_id as string, pkce().challenge, APPROVAL, "deny");
    expect(res.status).toBe(302);
    expect(new URL(res.headers.get("location") as string).searchParams.get("error")).toBe("access_denied");
  });

  it("PKCE verifier 错误、未注册的 redirect_uri、非 https 重定向都被拒", async () => {
    const reg = await register();
    const { challenge } = pkce();
    const code = new URL(
      (await approve(reg.json.client_id as string, challenge)).headers.get("location") as string,
    ).searchParams.get("code") as string;
    const basic = Buffer.from(`${reg.json.client_id}:${reg.json.client_secret}`).toString("base64");

    const badVerifier = await tokenRequest(
      { grant_type: "authorization_code", code, redirect_uri: REDIRECT, code_verifier: "nope" },
      basic,
    );
    expect(badVerifier.json.error).toBe("invalid_grant");

    const wrongSecret = await tokenRequest(
      { grant_type: "refresh_token", refresh_token: "x" },
      Buffer.from(`${reg.json.client_id}:bad`).toString("base64"),
    );
    expect(wrongSecret.status).toBe(401);

    const unregistered = await fetch(
      `${base}/oauth/authorize?client_id=${reg.json.client_id}&redirect_uri=${encodeURIComponent("https://evil.example/cb")}&response_type=code&code_challenge=${challenge}&code_challenge_method=S256`,
    );
    expect(unregistered.status).toBe(400);

    const nonHttps = await register({ redirect_uris: ["http://evil.example/cb"] });
    expect(nonHttps.status).toBe(400);
  });

  it("授权端点不带参数时渲染说明页（面板入口直达）", async () => {
    const res = await fetch(`${base}/oauth/authorize`);
    expect(res.status).toBe(200);
    const body = (await res.text()) as string;
    expect(body).toContain("/oauth/authorize");
  });

  it("授权令牌连错触发限速（同 IP 每分钟 5 次失败后 429）", async () => {
    const reg = await register();
    const { challenge } = pkce();
    for (let i = 0; i < 5; i += 1) {
      const res = await approve(reg.json.client_id as string, challenge, "bad");
      expect(res.status).toBe(401);
    }
    const blocked = await approve(reg.json.client_id as string, challenge, APPROVAL);
    expect(blocked.status).toBe(429);

    // 窗口过了就恢复
    nowMs += 61_000;
    const recovered = await approve(reg.json.client_id as string, challenge, APPROVAL);
    expect(recovered.status).toBe(302);
  });

  it("令牌以哈希落盘，重启后仍然有效", async () => {
    const reg = await register({ token_endpoint_auth_method: "none" });
    const { verifier, challenge } = pkce();
    const code = new URL(
      (await approve(reg.json.client_id as string, challenge)).headers.get("location") as string,
    ).searchParams.get("code") as string;
    const tok = await tokenRequest({
      grant_type: "authorization_code",
      code,
      redirect_uri: REDIRECT,
      code_verifier: verifier,
      client_id: reg.json.client_id as string,
    });

    const raw = fs.readFileSync(path.join(tmpDir, "oauth-store.json"), "utf-8");
    expect(raw).not.toContain(tok.json.access_token);
    expect(raw).not.toContain(tok.json.refresh_token);
    expect(raw).not.toContain(APPROVAL);

    const reloaded = new OAuthProvider({
      approvalSecret: APPROVAL,
      publicBaseUrl: () => base,
      storePath: path.join(tmpDir, "oauth-store.json"),
    });
    expect(reloaded.validateAccessToken(tok.json.access_token as string)).toBe(true);
    expect(reloaded.validateAccessToken("nexus_at_bogus")).toBe(false);
  });

  it("401 响应头指向 RFC 9728 元数据", () => {
    const header = provider.wwwAuthenticate();
    expect(header).toContain(`resource_metadata="${base}/.well-known/oauth-protected-resource"`);
    expect(header.startsWith("Bearer")).toBe(true);
  });

  it("多网页并发 refresh_token 续期在 30 秒宽限期内幂等返回同一组新令牌，超期后拒绝", async () => {
    const reg = await register({ client_name: "MultiTab" });
    const basic = Buffer.from(`${reg.json.client_id}:${reg.json.client_secret}`).toString("base64");
    const { verifier, challenge } = pkce();
    const code = new URL(
      (await approve(reg.json.client_id as string, challenge)).headers.get("location") as string,
    ).searchParams.get("code") as string;

    const initial = await tokenRequest(
      { grant_type: "authorization_code", code, redirect_uri: REDIRECT, code_verifier: verifier },
      basic,
    );
    expect(initial.status).toBe(200);
    const oldRefresh = initial.json.refresh_token as string;

    // 模拟两个网页标签同时发起 refresh_token 续期
    const [r1, r2] = await Promise.all([
      tokenRequest({ grant_type: "refresh_token", refresh_token: oldRefresh }, basic),
      tokenRequest({ grant_type: "refresh_token", refresh_token: oldRefresh }, basic),
    ]);
    expect(r1.status).toBe(200);
    expect(r2.status).toBe(200);
    expect(r1.json.access_token).toBe(r2.json.access_token);
    expect(r1.json.refresh_token).toBe(r2.json.refresh_token);
    expect(r1.json.refresh_token).not.toBe(oldRefresh);
    expect(provider.validateAccessToken(r1.json.access_token as string)).toBe(true);

    // 29 秒内再次用旧 refresh_token 续期仍幂等返回同一组新令牌
    nowMs += 29_000;
    const r3 = await tokenRequest({ grant_type: "refresh_token", refresh_token: oldRefresh }, basic);
    expect(r3.status).toBe(200);
    expect(r3.json.access_token).toBe(r1.json.access_token);
    expect(r3.json.refresh_token).toBe(r1.json.refresh_token);

    // 其他客户端不得借用宽限期内的旧 refresh_token
    const other = await register({ client_name: "OtherClient" });
    const otherBasic = Buffer.from(`${other.json.client_id}:${other.json.client_secret}`).toString("base64");
    const stolen = await tokenRequest({ grant_type: "refresh_token", refresh_token: oldRefresh }, otherBasic);
    expect(stolen.status).toBe(400);
    expect(stolen.json.error).toBe("invalid_grant");

    // 超过 30 秒后旧 refresh_token 自动清理并拒绝
    nowMs += 2_000;
    const expired = await tokenRequest({ grant_type: "refresh_token", refresh_token: oldRefresh }, basic);
    expect(expired.status).toBe(400);
    expect(expired.json.error).toBe("invalid_grant");

    // 宽限期落盘文件绝不泄露明文令牌
    const rawStore = fs.readFileSync(path.join(tmpDir, "oauth-store.json"), "utf-8");
    expect(rawStore).not.toContain(r1.json.access_token);
    expect(rawStore).not.toContain(r1.json.refresh_token);
    expect(rawStore).not.toContain(oldRefresh);
  });

  it("listAuthorizedClients 返回脱敏客户端列表，revokeClient 精准吊销单客户端并落盘", async () => {
    const regA = await register({ client_name: "Client A" });
    const regB = await register({ client_name: "Client B" });
    const basicA = Buffer.from(`${regA.json.client_id}:${regA.json.client_secret}`).toString("base64");
    const basicB = Buffer.from(`${regB.json.client_id}:${regB.json.client_secret}`).toString("base64");

    // 仅给 Client A 签发令牌
    const pkceA = pkce();
    const codeA = new URL(
      (await approve(regA.json.client_id as string, pkceA.challenge)).headers.get("location") as string,
    ).searchParams.get("code") as string;
    const tokA = await tokenRequest(
      { grant_type: "authorization_code", code: codeA, redirect_uri: REDIRECT, code_verifier: pkceA.verifier },
      basicA,
    );
    expect(tokA.status).toBe(200);

    // 刷新一次使旧 refresh_token 进入宽限期
    const refreshedA = await tokenRequest(
      { grant_type: "refresh_token", refresh_token: tokA.json.refresh_token as string },
      basicA,
    );
    expect(refreshedA.status).toBe(200);

    // 给 Client B 也签发令牌
    const pkceB = pkce();
    const codeB = new URL(
      (await approve(regB.json.client_id as string, pkceB.challenge)).headers.get("location") as string,
    ).searchParams.get("code") as string;
    const tokB = await tokenRequest(
      { grant_type: "authorization_code", code: codeB, redirect_uri: REDIRECT, code_verifier: pkceB.verifier },
      basicB,
    );
    expect(tokB.status).toBe(200);

    const clients = provider.listAuthorizedClients();
    expect(clients).toHaveLength(2);
    const serialized = JSON.stringify(clients);
    expect(serialized).not.toContain(regA.json.client_secret as string);
    expect(serialized).not.toContain(refreshedA.json.access_token as string);
    expect(serialized).not.toContain(refreshedA.json.refresh_token as string);

    const itemA = clients.find((c) => c.clientId === regA.json.client_id);
    expect(itemA).toMatchObject({
      clientId: regA.json.client_id,
      clientName: "Client A",
      redirectUris: [REDIRECT],
      hasActiveToken: true,
    });
    expect(typeof itemA?.createdAt).toBe("number");
    expect(typeof itemA?.lastUsedAt).toBe("number");

    // 吊销不存在的客户端返回 false
    expect(provider.revokeClient("nexus_client_nonexistent")).toBe(false);

    // 吊销 Client A：其 access token、refresh token 与宽限期旧 refresh token 全部失效，Client B 不受影响
    expect(provider.revokeClient(regA.json.client_id as string)).toBe(true);
    expect(provider.validateAccessToken(refreshedA.json.access_token as string)).toBe(false);
    expect(provider.validateAccessToken(tokB.json.access_token as string)).toBe(true);

    const retryGraceA = await tokenRequest(
      { grant_type: "refresh_token", refresh_token: tokA.json.refresh_token as string },
      basicA,
    );
    expect(retryGraceA.status).toBe(401);

    // 重新从磁盘加载后 Client A 仍已被彻底清除，Client B 仍有效
    const reloaded = new OAuthProvider({
      approvalSecret: APPROVAL,
      publicBaseUrl: () => base,
      storePath: path.join(tmpDir, "oauth-store.json"),
      now: () => nowMs,
    });
    expect(reloaded.listAuthorizedClients().map((c) => c.clientId)).toEqual([regB.json.client_id]);
    expect(reloaded.validateAccessToken(tokB.json.access_token as string)).toBe(true);
  });
});
