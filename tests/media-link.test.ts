import { afterEach, describe, expect, it } from "vitest";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { mkdtempSync, rmSync, truncateSync, unlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import type { AppConfig } from "../src/config.js";
import { createMcpService } from "../src/mcpService.js";
import type { TailscaleInfo } from "../src/tailscale.js";
import {
  NamedTunnelAdapter,
  TailscaleTunnelAdapter,
  TunnelCoordinator,
} from "../src/tunnelCoordinator.js";
import type { QuickAdapterContract } from "../src/tunnelCoordinator.js";
import { freePort, startServer } from "./support/server.js";
import type { RunningServer } from "./support/server.js";
import { makeTestConfig } from "./support/httpMock.js";
import { expectOk } from "./support/tool.js";

const PNG_BYTES = Buffer.from([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
  0xde, 0xad, 0xbe, 0xef,
]);
const JPEG_BYTES = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01]);
const WEBP_BYTES = Buffer.from("RIFF\x24\x00\x00\x00WEBPVP8 \x18\x00\x00\x00\x00\x01\x02", "latin1");
const GIF_BYTES = Buffer.from("GIF89a\x01\x00\x01\x00\x00\x00\x00;", "latin1");
const PDF_BYTES = Buffer.from("%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n", "utf8");

function textOf(result: Record<string, unknown>): string {
  const blocks = (Array.isArray(result.content) ? result.content : []) as Array<{
    type: string;
    text?: string;
  }>;
  return blocks.find((b) => b.type === "text")?.text ?? "";
}

function extractMediaPath(text: string, expectedOrigin: string): string {
  const escaped = expectedOrigin.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = new RegExp(`${escaped}(/media/[A-Za-z0-9_-]+)`).exec(text);
  expect(match, `未在返回文本中找到预期临时媒体链（origin=${expectedOrigin}）:\n${text}`).toBeTruthy();
  return match![1]!;
}

describe("read 临时媒体链端到端", () => {
  const tempDirs: string[] = [];
  const servers: RunningServer[] = [];

  afterEach(async () => {
    while (servers.length > 0) {
      await servers.pop()!.stop();
    }
    while (tempDirs.length > 0) {
      rmSync(tempDirs.pop()!, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    }
  });

  function makeSandbox(): string {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexus-media-e2e-"));
    tempDirs.push(dir);
    return dir;
  }

  async function connectHttp(server: RunningServer): Promise<{ client: Client; close(): Promise<void> }> {
    const transport = new StreamableHTTPClientTransport(server.mcpUrl);
    const client = new Client({ name: "vitest-media", version: "0.1.0" });
    await client.connect(transport);
    return {
      client,
      async close() {
        await transport.terminateSession().catch(() => {});
        await client.close().catch(() => {});
      },
    };
  }

  it(
    "支持 PNG/JPEG/WebP/GIF/PDF 签发与逐字节无损下载、消费即焚、无效令牌 404 及参数边界",
    async () => {
      const root = makeSandbox();
      const samples: Array<{ name: string; bytes: Buffer; mime: string }> = [
        { name: "photo.png", bytes: PNG_BYTES, mime: "image/png" },
        { name: "shot.jpg", bytes: JPEG_BYTES, mime: "image/jpeg" },
        { name: "render.webp", bytes: WEBP_BYTES, mime: "image/webp" },
        { name: "anim.gif", bytes: GIF_BYTES, mime: "image/gif" },
        { name: "datasheet.pdf", bytes: PDF_BYTES, mime: "application/pdf" },
      ];
      for (const s of samples) {
        writeFileSync(path.join(root, s.name), s.bytes);
      }
      writeFileSync(path.join(root, "logo.svg"), '<svg xmlns="http://www.w3.org/2000/svg"></svg>\n', "utf8");
      writeFileSync(path.join(root, "doc.docx"), Buffer.from("PK\x03\x04\x14\x00\x00\x00word/document.xml", "latin1"));

      const tunnelOrigin = "https://media-test.example.com";
      const server = await startServer({ root, tunnelUrl: `${tunnelOrigin}/nested/` });
      servers.push(server);
      const session = await connectHttp(server);

      try {
        for (const s of samples) {
          const res = await session.client.callTool({ name: "read", arguments: { path: s.name } });
          expectOk(res);
          const blocks = res.content as Array<{ type: string; text?: string }>;
          expect(blocks).toHaveLength(1);
          expect(blocks[0]?.type).toBe("text");

          const text = textOf(res);
          expect(text).toContain(`[媒体 ${s.name} | ${s.mime} |`);
          expect(text).toContain("180 秒");
          expect(text).toContain("Google-Agent");
          expect(text).toContain("立即删除");

          const mediaPath = extractMediaPath(text, tunnelOrigin);
          const download = await fetch(`http://127.0.0.1:${server.port}${mediaPath}`);
          expect(download.status).toBe(200);
          expect(download.headers.get("content-type")).toBe(s.mime);
          expect(download.headers.get("content-length")).toBe(String(s.bytes.length));
          expect(download.headers.get("x-content-type-options")).toBe("nosniff");
          expect(download.headers.get("cache-control")).toBe("no-store");
          expect(download.headers.get("referrer-policy")).toBe("no-referrer");
          expect(download.headers.get("x-robots-tag")).toBe("noindex, nofollow");

          const received = Buffer.from(await download.arrayBuffer());
          expect(received.equals(s.bytes)).toBe(true);

          // 消费即焚：二次拉取返回隐身 404
          const replay = await fetch(`http://127.0.0.1:${server.port}${mediaPath}`);
          expect(replay.status).toBe(404);
          expect(await replay.json()).toEqual({ error: "Not Found" });
        }

        // 无效令牌返回隐身 404
        const bogus = await fetch(`http://127.0.0.1:${server.port}/media/nonexistent_token_123`);
        expect(bogus.status).toBe(404);
        expect(await bogus.json()).toEqual({ error: "Not Found" });

        // 合法 offset/limit 静默忽略并注明；非法 offset=0 仍被拒绝
        const withPaging = await session.client.callTool({
          name: "read",
          arguments: { path: "photo.png", offset: 2, limit: 10 },
        });
        expectOk(withPaging);
        expect(textOf(withPaging)).toContain("已忽略 offset/limit");

        const badOffset = await session.client.callTool({
          name: "read",
          arguments: { path: "photo.png", offset: 0 },
        });
        expect(badOffset.isError).toBe(true);

        // SVG 维持文本源码，.docx 维持二进制拦截
        const svgRes = await session.client.callTool({ name: "read", arguments: { path: "logo.svg" } });
        expectOk(svgRes);
        expect(textOf(svgRes)).toContain("<svg");
        expect(textOf(svgRes)).not.toContain("/media/");

        const docxRes = await session.client.callTool({ name: "read", arguments: { path: "doc.docx" } });
        expect(docxRes.isError).toBe(true);
        expect(textOf(docxRes)).toContain("NUL");
      } finally {
        await session.close();
      }
    },
    30_000,
  );

  it(
    "未配置公网隧道时返回可读提示而不签发 127.0.0.1 地址",
    async () => {
      const root = makeSandbox();
      writeFileSync(path.join(root, "pic.png"), PNG_BYTES);
      const server = await startServer({ root });
      servers.push(server);
      const session = await connectHttp(server);

      try {
        const res = await session.client.callTool({ name: "read", arguments: { path: "pic.png" } });
        expectOk(res);
        const text = textOf(res);
        expect(text).toContain("未启用公网隧道");
        expect(text).not.toContain("127.0.0.1");
        expect(text).not.toContain("/media/");
      } finally {
        await session.close();
      }
    },
    20_000,
  );

  it(
    "公网代理头下入口门禁按 google 与 any 模式正确放行或隐身 404",
    async () => {
      const root = makeSandbox();
      writeFileSync(path.join(root, "pic.png"), PNG_BYTES);
      const tunnelOrigin = "https://gate-test.example.com";

      // 1) ingressMode: "google" — 合规 Google-Agent 放行，非合规 UA 隐身 404（且不消耗令牌）
      const googleServer = await startServer({
        root,
        tunnelUrl: tunnelOrigin,
        ingressMode: "google",
      });
      servers.push(googleServer);
      const gSession = await connectHttp(googleServer);
      try {
        const issued = await gSession.client.callTool({ name: "read", arguments: { path: "pic.png" } });
        expectOk(issued);
        const mediaPath = extractMediaPath(textOf(issued), tunnelOrigin);

        const blockedUa = await fetch(`http://127.0.0.1:${googleServer.port}${mediaPath}`, {
          headers: {
            "CF-Connecting-IP": "198.51.100.25",
            "User-Agent": "curl/8.5.0",
          },
        });
        expect(blockedUa.status).toBe(404);
        expect(await blockedUa.json()).toEqual({ error: "Not Found" });

        // 被门禁拦截不应消耗令牌，合规 Google-Agent 仍能成功下载
        const allowedUa = await fetch(`http://127.0.0.1:${googleServer.port}${mediaPath}`, {
          headers: {
            "CF-Connecting-IP": "198.51.100.25",
            "User-Agent": "Mozilla/5.0 (compatible; Google-Agent; +https://developers.google.com/)",
          },
        });
        expect(allowedUa.status).toBe(200);
        expect(Buffer.from(await allowedUa.arrayBuffer()).equals(PNG_BYTES)).toBe(true);
      } finally {
        await gSession.close();
      }

      // 2) ingressMode: "any" — 仅凭有效令牌即可放行（无需 Google-Agent UA）
      const anyServer = await startServer({
        root,
        tunnelUrl: tunnelOrigin,
        ingressMode: "any",
      });
      servers.push(anyServer);
      const aSession = await connectHttp(anyServer);
      try {
        const issued = await aSession.client.callTool({ name: "read", arguments: { path: "pic.png" } });
        expectOk(issued);
        const mediaPath = extractMediaPath(textOf(issued), tunnelOrigin);

        const allowed = await fetch(`http://127.0.0.1:${anyServer.port}${mediaPath}`, {
          headers: {
            "CF-Connecting-IP": "198.51.100.25",
            "User-Agent": "custom-client/1.0",
          },
        });
        expect(allowed.status).toBe(200);
        expect(Buffer.from(await allowed.arrayBuffer()).equals(PNG_BYTES)).toBe(true);
      } finally {
        await aSession.close();
      }
    },
    30_000,
  );

  it(
    "并发双 GET 原子消费、非 GET 方法不消耗令牌、签发后文件删除/超限/篡改均返回隐身 404",
    async () => {
      const root = makeSandbox();
      writeFileSync(path.join(root, "race.png"), PNG_BYTES);
      writeFileSync(path.join(root, "methods.png"), PNG_BYTES);
      writeFileSync(path.join(root, "gone.png"), PNG_BYTES);
      writeFileSync(path.join(root, "grow.png"), PNG_BYTES);
      writeFileSync(path.join(root, "tamper.png"), PNG_BYTES);

      const tunnelOrigin = "https://boundary-test.example.com";
      const server = await startServer({ root, tunnelUrl: tunnelOrigin });
      servers.push(server);
      const session = await connectHttp(server);

      try {
        // 1) 并发双 GET：仅 1 个 200 返回完整字节，另 1 个立即隐身 404
        const raceRes = await session.client.callTool({ name: "read", arguments: { path: "race.png" } });
        expectOk(raceRes);
        const racePath = extractMediaPath(textOf(raceRes), tunnelOrigin);
        const [r1, r2] = await Promise.all([
          fetch(`http://127.0.0.1:${server.port}${racePath}`),
          fetch(`http://127.0.0.1:${server.port}${racePath}`),
        ]);
        const statuses = [r1.status, r2.status].sort((a, b) => a - b);
        expect(statuses).toEqual([200, 404]);
        const winner = r1.status === 200 ? r1 : r2;
        const loser = r1.status === 404 ? r1 : r2;
        expect(Buffer.from(await winner.arrayBuffer()).equals(PNG_BYTES)).toBe(true);
        expect(await loser.json()).toEqual({ error: "Not Found" });

        // 2) 非 GET 方法（POST / HEAD / PUT）返回隐身 404 且不消耗令牌，紧随其后的 GET 仍成功
        const methodRes = await session.client.callTool({ name: "read", arguments: { path: "methods.png" } });
        expectOk(methodRes);
        const methodPath = extractMediaPath(textOf(methodRes), tunnelOrigin);
        for (const method of ["POST", "HEAD", "PUT"] as const) {
          const badMethod = await fetch(`http://127.0.0.1:${server.port}${methodPath}`, { method });
          expect(badMethod.status).toBe(404);
          if (method !== "HEAD") {
            expect(await badMethod.json()).toEqual({ error: "Not Found" });
          }
        }
        const okGet = await fetch(`http://127.0.0.1:${server.port}${methodPath}`);
        expect(okGet.status).toBe(200);
        expect(Buffer.from(await okGet.arrayBuffer()).equals(PNG_BYTES)).toBe(true);

        // 3) 签发后下载前目标文件被删除 -> 隐身 404（绝不 500）
        const goneRes = await session.client.callTool({ name: "read", arguments: { path: "gone.png" } });
        expectOk(goneRes);
        const gonePath = extractMediaPath(textOf(goneRes), tunnelOrigin);
        unlinkSync(path.join(root, "gone.png"));
        const goneDl = await fetch(`http://127.0.0.1:${server.port}${gonePath}`);
        expect(goneDl.status).toBe(404);
        expect(await goneDl.json()).toEqual({ error: "Not Found" });

        // 4) 签发后下载前目标文件膨胀超 40 MiB -> 隐身 404
        const growRes = await session.client.callTool({ name: "read", arguments: { path: "grow.png" } });
        expectOk(growRes);
        const growPath = extractMediaPath(textOf(growRes), tunnelOrigin);
        truncateSync(path.join(root, "grow.png"), 40 * 1024 * 1024 + 1);
        const growDl = await fetch(`http://127.0.0.1:${server.port}${growPath}`);
        expect(growDl.status).toBe(404);
        expect(await growDl.json()).toEqual({ error: "Not Found" });

        // 5) 签发后下载前目标文件被篡改为非白名单内容 -> 隐身 404
        const tamperRes = await session.client.callTool({ name: "read", arguments: { path: "tamper.png" } });
        expectOk(tamperRes);
        const tamperPath = extractMediaPath(textOf(tamperRes), tunnelOrigin);
        writeFileSync(path.join(root, "tamper.png"), "plain text now\n", "utf8");
        const tamperDl = await fetch(`http://127.0.0.1:${server.port}${tamperPath}`);
        expect(tamperDl.status).toBe(404);
        expect(await tamperDl.json()).toEqual({ error: "Not Found" });

        // 服务仍健康可用
        const health = await fetch(`http://127.0.0.1:${server.port}/health`);
        expect(health.status).toBe(200);
      } finally {
        await session.close();
      }
    },
    30_000,
  );

  it(
    "动态隧道切换（临时隧道 / Tailscale Funnel 未开启不劫持 / 命名隧道 / 清空）与 revokeAllAuth() 实时生效",
    async () => {
      const root = makeSandbox();
      writeFileSync(path.join(root, "live.png"), PNG_BYTES);
      const port = await freePort();
      const prevConfigEnv = process.env.NEXUS_MCP_CONFIG;
      const prevCidrEnv = process.env.NEXUS_GOOGLE_CIDR_URL;
      const cfgDir = makeSandbox();
      const cfgPath = path.join(cfgDir, "config.json");
      let service: ReturnType<typeof createMcpService> | undefined;
      let transport: StreamableHTTPClientTransport | undefined;
      let client: Client | undefined;

      try {
        process.env.NEXUS_MCP_CONFIG = cfgPath;
        process.env.NEXUS_GOOGLE_CIDR_URL = "off";

        const config: AppConfig = makeTestConfig({
          root,
          port,
          token: "",
          tunnelMode: "none",
          tunnelUrl: undefined,
          tailscaleUrl: undefined,
        });

        let quickRunning = false;
        let quickUrl: string | undefined;
        const quickAdapter: QuickAdapterContract = {
          mode: "quick",
          isConfigured: () => true,
          isRunning: () => quickRunning,
          async start() {
            quickRunning = true;
            quickUrl = "https://quick-dyn.trycloudflare.com/nested/path/";
            return { started: true, pid: 1234 };
          },
          async stop() {
            quickRunning = false;
            quickUrl = undefined;
          },
          async shutdown() {
            quickRunning = false;
            quickUrl = undefined;
          },
          currentUrl: () => (quickRunning ? quickUrl : undefined),
          dynamicUrls: () => (quickRunning && quickUrl ? [quickUrl] : []),
          async status() {
            return { mode: "quick", state: quickRunning ? "up" : "down", label: "stub", detail: "" };
          },
        };

        let tsFunnelActive = false;
        const tsUrl = "https://box.tail123.ts.net/trailing/";
        const tailscaleAdapter = new TailscaleTunnelAdapter({
          detect: async (): Promise<TailscaleInfo> => ({
            installed: true,
            loggedIn: true,
            funnelActive: tsFunnelActive,
            url: tsUrl,
          }),
          enable: async (): Promise<TailscaleInfo> => ({
            installed: true,
            loggedIn: true,
            funnelActive: tsFunnelActive,
            url: tsUrl,
          }),
          disable: async () => {
            tsFunnelActive = false;
          },
        });

        const namedAdapter = new NamedTunnelAdapter(config, {
          start: async () => ({ started: true, pid: 2345 }),
          stop: async () => undefined,
          stopManaged: async () => undefined,
          syncOptions: async () => undefined,
          cancelPendingRestart: () => undefined,
          status: async () => ({ running: true, exeMissing: false, configMissing: false }),
        } as unknown as ConstructorParameters<typeof NamedTunnelAdapter>[1]);

        service = createMcpService(config);
        const activeService = service;
        const coordinator = new TunnelCoordinator({
          config,
          getLocalPort: () => activeService.port(),
          onPublicUrlsChange: (urls) => activeService.setDynamicPublicUrls(urls),
          saveConfig: () => undefined,
          adapters: {
            named: namedAdapter,
            quick: quickAdapter,
            tailscale: tailscaleAdapter,
          },
        });
        service.setActivePublicUrlProvider(() => coordinator.activeMediaUrl());

        await service.start();
        transport = new StreamableHTTPClientTransport(new URL(service.url()));
        client = new Client({ name: "vitest-dyn-tunnel", version: "0.1.0" });
        await client.connect(transport);

        // 1) 初始 mode=none 且无 tunnelUrl -> 可读无隧道提示
        const resNone = await client.callTool({ name: "read", arguments: { path: "live.png" } });
        expectOk(resNone);
        expect(textOf(resNone)).toContain("未启用公网隧道");

        // 2) 切到临时隧道（带路径与尾部 /）-> 同一会话无需重连，实时归一为纯 origin
        await coordinator.switchMode("quick");
        const resQuick = await client.callTool({ name: "read", arguments: { path: "live.png" } });
        expectOk(resQuick);
        const quickMediaPath = extractMediaPath(textOf(resQuick), "https://quick-dyn.trycloudflare.com");

        // 3) revokeAllAuth() 立即清空已签发未消费令牌 -> 返回隐身 404
        await service.revokeAllAuth();
        const afterRevoke = await fetch(`http://127.0.0.1:${service.port()}${quickMediaPath}`);
        expect(afterRevoke.status).toBe(404);
        expect(await afterRevoke.json()).toEqual({ error: "Not Found" });

        // 重新建连会话继续验证动态隧道切换
        await client.close().catch(() => {});
        const transport2 = new StreamableHTTPClientTransport(new URL(service.url()));
        const client2 = new Client({ name: "vitest-dyn-tunnel-2", version: "0.1.0" });
        try {
          await client2.connect(transport2);
          // 4) 切到 tailscale 但 funnelActive=false -> 不得劫持，返回无隧道提示
          tsFunnelActive = false;
          await coordinator.switchMode("tailscale");
          const resTsOff = await client2.callTool({ name: "read", arguments: { path: "live.png" } });
          expectOk(resTsOff);
          expect(textOf(resTsOff)).toContain("未启用公网隧道");

          // 5) 启用 Tailscale Funnel（funnelActive=true，带路径）-> 同一会话实时签发归一后的 pure origin
          tsFunnelActive = true;
          await coordinator.start();
          const resTsOn = await client2.callTool({ name: "read", arguments: { path: "live.png" } });
          expectOk(resTsOn);
          extractMediaPath(textOf(resTsOn), "https://box.tail123.ts.net");

          // 6) 切回命名隧道（带路径）-> Tailscale 停止后不劫持命名隧道
          config.tunnelUrl = "https://named-dyn.example.com/sub/";
          await coordinator.switchMode("named");
          const resNamed = await client2.callTool({ name: "read", arguments: { path: "live.png" } });
          expectOk(resNamed);
          extractMediaPath(textOf(resNamed), "https://named-dyn.example.com");

          // 7) 切回 none 且清空 tunnelUrl -> 恢复可读无隧道提示
          config.tunnelUrl = undefined;
          await coordinator.switchMode("none");
          const resCleared = await client2.callTool({ name: "read", arguments: { path: "live.png" } });
          expectOk(resCleared);
          expect(textOf(resCleared)).toContain("未启用公网隧道");
        } finally {
          await transport2.terminateSession().catch(() => {});
          await client2.close().catch(() => {});
        }
      } finally {
        await transport?.terminateSession().catch(() => {});
        await client?.close().catch(() => {});
        await service?.stop();
        if (prevConfigEnv === undefined) delete process.env.NEXUS_MCP_CONFIG;
        else process.env.NEXUS_MCP_CONFIG = prevConfigEnv;
        if (prevCidrEnv === undefined) delete process.env.NEXUS_GOOGLE_CIDR_URL;
        else process.env.NEXUS_GOOGLE_CIDR_URL = prevCidrEnv;
      }
    },
    30_000,
  );
});
