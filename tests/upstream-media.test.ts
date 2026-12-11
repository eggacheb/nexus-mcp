import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { afterEach, describe, expect, it } from "vitest";
import { transformUpstreamToolResult } from "../src/upstreamMedia.js";
import { startServer } from "./support/server.js";
import { startUpstreamStub } from "./support/upstreamStub.js";

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

// 合法最小光栅测试样本
const PNG_BYTES = Buffer.from([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
]);
const JPEG_BYTES = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46]);
const WEBP_BYTES = Buffer.from([
  0x52, 0x49, 0x46, 0x46, 0x14, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x20,
]);
const GIF_BYTES = Buffer.from("GIF89a\x01\x00\x01\x00\x00\x00\x00;", "binary");

const cleanups: Array<() => Promise<void> | void> = [];

afterEach(async () => {
  while (cleanups.length > 0) {
    const fn = cleanups.pop()!;
    await fn();
  }
});

async function connectHttpClient(url: URL, token: string): Promise<Client> {
  const client = new Client({ name: "upstream-media-test", version: "1.0.0" });
  const transport = new StreamableHTTPClientTransport(url, {
    requestInit: {
      headers: { Authorization: `Bearer ${token}` },
    },
  });
  await client.connect(transport);
  cleanups.push(async () => {
    await client.close().catch(() => undefined);
  });
  return client;
}

function extractMediaPath(text: string): string {
  const match = text.match(/https?:\/\/[^\s]+\/media\/([A-Za-z0-9_-]+)/);
  if (!match) {
    throw new Error(`未在返回文本中找到临时媒体链: ${text}`);
  }
  return `/media/${match[1]}`;
}

describe("上游 ImageContent 自动转内存型临时媒体链端到端验收", () => {
  it("活跃公网隧道下将合法光栅图转为内存型临时媒体链（魔数 MIME 优先、消费即焚、nosniff），多图独立降级，SVG 透传，畸形/伪造降级，structuredContent 转换前双写", async () => {
    const oversizedPng = Buffer.concat([PNG_BYTES, Buffer.alloc(1024 * 1024 + 64, 0x42)]);

    const stub = await startUpstreamStub({
      transport: "streamable-http",
      tools: [
        {
          tool: {
            name: "shot_disguised_jpeg",
            description: "returns jpeg bytes disguised as uppercase image/png with params",
            inputSchema: { type: "object", properties: {} },
          },
          handler: () => ({
            content: [
              {
                type: "image",
                mimeType: "IMAGE/PNG; charset=utf-8",
                data: JPEG_BYTES.toString("base64"),
              },
            ],
            structuredContent: { shot: "ok", width: 1280 },
          }),
        },
        {
          tool: {
            name: "shot_multi",
            description: "valid webp + gif + oversized png + svg",
            inputSchema: { type: "object", properties: {} },
          },
          handler: () => ({
            content: [
              { type: "image", mimeType: "image/webp", data: WEBP_BYTES.toString("base64") },
              { type: "image", mimeType: "image/gif", data: GIF_BYTES.toString("base64") },
              { type: "image", mimeType: "image/png", data: oversizedPng.toString("base64") },
              {
                type: "image",
                mimeType: "image/svg+xml",
                data: Buffer.from("<svg/>").toString("base64"),
              },
            ],
          }),
        },
        {
          tool: {
            name: "shot_bad",
            description: "magic mismatch payload",
            inputSchema: { type: "object", properties: {} },
          },
          handler: () => ({
            content: [
              {
                type: "image",
                mimeType: "image/png",
                data: Buffer.from("<html>fake</html>").toString("base64"),
              },
            ],
          }),
        },
      ],
    });
    cleanups.push(() => stub.stop());

    const srv = await startServer({
      token: "media-secret-token",
      tunnelUrl: "https://media-demo.example.com",
      ingressMode: "any",
      upstreams: {
        pw: { url: stub.url },
      },
      upstreamMedia: { maxImageMb: 1, maxTotalMb: 2 },
    });
    cleanups.push(() => srv.stop());

    const client = await connectHttpClient(srv.mcpUrl, "media-secret-token");
    await client.listTools();

    // 1. 伪装为 IMAGE/PNG 的 JPEG：魔数嗅探为 image/jpeg + structuredContent 在图片转换前已双写并合并进单条 TextContent
    const res1 = await client.callTool({ name: "pw__shot_disguised_jpeg", arguments: {} });
    const items1 = res1.content as Array<{ type: string; text?: string }>;
    expect(items1.length).toBe(1);
    const mergedItem1 = items1[0]!;
    expect(mergedItem1.type).toBe("text");
    expect(mergedItem1.text).toContain("image/jpeg");
    expect(mergedItem1.text).toContain("https://media-demo.example.com/media/");
    expect(mergedItem1.text).toContain("180");
    expect(mergedItem1.text).toContain(JSON.stringify({ shot: "ok", width: 1280 }));

    const mediaPath1 = extractMediaPath(mergedItem1.text!);
    const dl1 = await fetch(`${srv.mcpUrl.origin}${mediaPath1}`);
    expect(dl1.status).toBe(200);
    expect(dl1.headers.get("content-type")).toBe("image/jpeg");
    expect(dl1.headers.get("x-content-type-options")).toBe("nosniff");
    const dl1Bytes = Buffer.from(await dl1.arrayBuffer());
    expect(dl1Bytes.equals(JPEG_BYTES)).toBe(true);

    // 消费即焚：二次拉取返回 404
    const dl1Again = await fetch(`${srv.mcpUrl.origin}${mediaPath1}`);
    expect(dl1Again.status).toBe(404);

    // 2. 多图逐张转换：WebP & GIF 成功建链，超限 PNG 降级不回滚（相邻文本合并为单块），SVG 原样透传
    const res2 = await client.callTool({ name: "pw__shot_multi", arguments: {} });
    const items2 = res2.content as Array<{ type: string; text?: string; mimeType?: string }>;
    expect(items2.length).toBe(2);
    expect(items2[0]?.type).toBe("text");
    const multiText = items2[0]!.text!;
    expect(multiText).toContain("image/webp");
    expect(multiText).toContain("image/gif");
    expect(multiText).toContain("超过单张上限");
    expect(items2[1]?.type).toBe("image");
    expect(items2[1]?.mimeType).toBe("image/svg+xml");

    const allMediaMatches = [...multiText.matchAll(/https?:\/\/[^\s]+\/media\/([A-Za-z0-9_-]+)/g)];
    expect(allMediaMatches.length).toBe(2);
    const webpPath = `/media/${allMediaMatches[0]![1]}`;
    const webpRes = await fetch(`${srv.mcpUrl.origin}${webpPath}`);
    expect(webpRes.status).toBe(200);
    expect(webpRes.headers.get("content-type")).toBe("image/webp");
    expect(Buffer.from(await webpRes.arrayBuffer()).equals(WEBP_BYTES)).toBe(true);

    const gifPath = `/media/${allMediaMatches[1]![1]}`;
    const gifRes = await fetch(`${srv.mcpUrl.origin}${gifPath}`);
    expect(gifRes.status).toBe(200);
    expect(gifRes.headers.get("content-type")).toBe("image/gif");
    expect(Buffer.from(await gifRes.arrayBuffer()).equals(GIF_BYTES)).toBe(true);

    // 3. 魔数伪造优雅降级为可读 TextContent，不报错中断
    const res3 = await client.callTool({ name: "pw__shot_bad", arguments: {} });
    expect(res3.isError).not.toBe(true);
    const items3 = res3.content as Array<{ type: string; text?: string }>;
    expect(items3.length).toBe(1);
    expect(items3[0]?.text).toContain("魔数");

    // 4. 非法 Base64、data: URI 前缀、原始超长 OOM 预检与含 ASCII 换行的合法 Base64（全部合并为单条 TextContent）
    const transformed = transformUpstreamToolResult(
      {
        content: [
          { type: "image", mimeType: "image/png", data: "not-valid-base64!!!" },
          { type: "image", mimeType: "image/png", data: `data:image/png;base64,${PNG_BYTES.toString("base64")}` },
          { type: "image", mimeType: "image/png", data: "A".repeat(4096) },
          {
            type: "image",
            mimeType: "image/png",
            data: `${PNG_BYTES.toString("base64").slice(0, 8)}\r\n ${PNG_BYTES.toString("base64").slice(8)}`,
          },
        ],
      },
      {
        hasActivePublicTunnel: () => true,
        getMaxImageBytes: () => 512,
        issueBufferMediaLink: ({ mimeType }) => ({
          url: `https://media-demo.example.com/media/tok_${mimeType.replace("/", "_")}`,
          expiresAt: Date.now() + 180_000,
        }),
      },
    );
    const tItems = transformed.content as Array<{ type: string; text?: string }>;
    expect(tItems.length).toBe(1);
    expect(tItems[0]?.text).toContain("Base64");
    expect(tItems[0]?.text).toContain("data:");
    expect(tItems[0]?.text).toContain("超过单张上限");
    expect(tItems[0]?.text).toContain("https://media-demo.example.com/media/tok_image_png");
  }, 30_000);

  it("无活跃公网隧道与 --stdio 模式下原样透传 ImageContent 不做转换", async () => {
    const stub = await startUpstreamStub({
      transport: "streamable-http",
      tools: [
        {
          tool: {
            name: "shot",
            description: "png shot",
            inputSchema: { type: "object", properties: {} },
          },
          handler: () => ({
            content: [{ type: "image", mimeType: "image/png", data: PNG_BYTES.toString("base64") }],
          }),
        },
      ],
    });
    cleanups.push(() => stub.stop());

    // 1) HTTP 无隧道：原样透传 ImageContent
    const srv = await startServer({
      token: "no-tunnel-token",
      upstreams: { pw: { url: stub.url } },
    });
    cleanups.push(() => srv.stop());

    const client = await connectHttpClient(srv.mcpUrl, "no-tunnel-token");
    await client.listTools();
    const httpRes = await client.callTool({ name: "pw__shot", arguments: {} });
    const httpItem = (httpRes.content as Array<{ type: string; mimeType?: string; data?: string }>)[0]!;
    expect(httpItem.type).toBe("image");
    expect(httpItem.mimeType).toBe("image/png");
    expect(httpItem.data).toBe(PNG_BYTES.toString("base64"));

    // 2) --stdio 模式：即使配置了 tunnelUrl 也原样透传 ImageContent
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "nexus-stdio-media-"));
    cleanups.push(() => rmSync(tmpDir, { recursive: true, force: true }));
    const cfgPath = path.join(tmpDir, "config.json");
    writeFileSync(
      cfgPath,
      JSON.stringify({
        root: tmpDir,
        transport: "stdio",
        tunnelUrl: "https://media-demo.example.com",
        upstreams: { pw: { url: stub.url } },
      }),
      "utf8",
    );

    const stdioTransport = new StdioClientTransport({
      command: process.execPath,
      args: [path.join(projectRoot, "dist", "index.js"), "--stdio"],
      env: { ...process.env, NEXUS_MCP_CONFIG: cfgPath },
    });
    const stdioClient = new Client({ name: "stdio-media-test", version: "1.0.0" });
    await stdioClient.connect(stdioTransport);
    try {
      await stdioClient.listTools();
      const stdioRes = await stdioClient.callTool({ name: "pw__shot", arguments: {} });
      const stdioItem = (stdioRes.content as Array<{ type: string; mimeType?: string; data?: string }>)[0]!;
      expect(stdioItem.type).toBe("image");
      expect(stdioItem.mimeType).toBe("image/png");
      expect(stdioItem.data).toBe(PNG_BYTES.toString("base64"));
    } finally {
      await stdioClient.close();
    }
  }, 30_000);

  it("活跃公网隧道下将相邻 TextContent 合并为单块（防止只保留最后一块的远程客户端吞掉临时媒体链或前序文本）", () => {
    const ctx = {
      hasActivePublicTunnel: () => true,
      getMaxImageBytes: () => 1024 * 1024,
      issueBufferMediaLink: ({ mimeType }: { buffer: Buffer; mimeType: string }) => ({
        url: `https://media-demo.example.com/media/tok_${mimeType.replace("/", "_")}`,
        expiresAt: Date.now() + 180_000,
      }),
    };

    // 1. 复现 everything-get-tiny-image：[text, image, text] 应合并为单条 TextContent
    const tinyImageRes = transformUpstreamToolResult(
      {
        content: [
          { type: "text", text: "This is a tiny image:" },
          { type: "image", mimeType: "image/png", data: PNG_BYTES.toString("base64") },
          { type: "text", text: "The image above is the MCP logo." },
        ],
      },
      ctx,
    );
    const tinyItems = tinyImageRes.content as Array<{ type: string; text?: string }>;
    expect(tinyItems.length).toBe(1);
    expect(tinyItems[0]?.type).toBe("text");
    expect(tinyItems[0]?.text).toContain("This is a tiny image:");
    expect(tinyItems[0]?.text).toContain("https://media-demo.example.com/media/tok_image_png");
    expect(tinyItems[0]?.text).toContain("The image above is the MCP logo.");

    // 2. 纯多段文本（无图片）同样合并为单条 TextContent
    const multiTextRes = transformUpstreamToolResult(
      {
        content: [
          { type: "text", text: "First line" },
          { type: "text", text: "Second line" },
        ],
      },
      ctx,
    );
    const multiTextItems = multiTextRes.content as Array<{ type: string; text?: string }>;
    expect(multiTextItems.length).toBe(1);
    expect(multiTextItems[0]?.text).toBe("First line\n\nSecond line");
  });

  it("上游超大文本返回按约 65%/35% 头尾截断且 UTF-8/emoji 不乱码，同响应图片临时媒体链块绝不被截断，structuredContent 不受损", () => {
    const mediaUrl = "https://media-demo.example.com/media/tok_keep_intact";
    const ctx = {
      hasActivePublicTunnel: () => true,
      getMaxImageBytes: () => 1024 * 1024,
      getMaxTextBytes: () => 4 * 1024,
      issueBufferMediaLink: () => ({
        url: mediaUrl,
        expiresAt: Date.now() + 180_000,
      }),
    };

    // 1. 未超限原样透传
    const shortText = "短文本消息😀中文正常";
    const shortRes = transformUpstreamToolResult(
      { content: [{ type: "text", text: shortText }], structuredContent: { ok: true } },
      ctx,
    );
    expect((shortRes.content as Array<{ text?: string }>)[0]?.text).toBe(shortText);
    expect((shortRes as { structuredContent?: unknown }).structuredContent).toEqual({ ok: true });

    // 2. 超限含多字节中文与 4 字节 emoji：头尾截断不产生 U+FFFD 或孤立代理项，且同响应图片临时媒体链完整保留
    const headMarker = "HEAD_START_中文🚀";
    const tailMarker = "🎉中文_TAIL_END";
    const hugeBody = `${headMarker}${"中🚀文😀".repeat(800)}${tailMarker}`;
    const originalBytes = Buffer.byteLength(hugeBody, "utf8");
    expect(originalBytes).toBeGreaterThan(4 * 1024);

    const truncatedRes = transformUpstreamToolResult(
      {
        content: [
          { type: "text", text: hugeBody },
          { type: "image", mimeType: "image/png", data: PNG_BYTES.toString("base64") },
        ],
        structuredContent: { count: 999, intact: true },
      },
      ctx,
    );
    expect((truncatedRes as { structuredContent?: unknown }).structuredContent).toEqual({
      count: 999,
      intact: true,
    });
    const mergedText = (truncatedRes.content as Array<{ type: string; text?: string }>)[0]?.text ?? "";
    expect(mergedText.startsWith(headMarker)).toBe(true);
    expect(mergedText).toContain(tailMarker);
    expect(mergedText).toContain("上游输出过长已截断");
    expect(mergedText).toContain(`${originalBytes} 字节`);
    expect(mergedText).toContain(mediaUrl);
    expect(mergedText).toContain("[上游图片临时媒体链");
    // 严禁产生 UTF-8 替换字符 U+FFFD 或孤立 UTF-16 代理项
    expect(mergedText).not.toContain("\uFFFD");
    expect(Buffer.from(mergedText, "utf8").toString("utf8")).toBe(mergedText);

    // 3. 无活跃公网隧道时同样对超限文本生效，同时原样透传 ImageContent
    const noTunnelRes = transformUpstreamToolResult(
      {
        content: [
          { type: "text", text: hugeBody },
          { type: "image", mimeType: "image/png", data: PNG_BYTES.toString("base64") },
        ],
      },
      {
        ...ctx,
        hasActivePublicTunnel: () => false,
      },
    );
    const noTunnelItems = noTunnelRes.content as Array<{ type: string; text?: string; mimeType?: string }>;
    expect(noTunnelItems.length).toBe(2);
    expect(noTunnelItems[0]?.type).toBe("text");
    expect(noTunnelItems[0]?.text).toContain("上游输出过长已截断");
    expect(Buffer.byteLength(noTunnelItems[0]!.text!, "utf8")).toBeLessThanOrEqual(4 * 1024);
    expect(Buffer.from(noTunnelItems[0]!.text!, "utf8").toString("utf8")).toBe(noTunnelItems[0]!.text!);
    expect(noTunnelItems[1]?.type).toBe("image");
    expect(noTunnelItems[1]?.mimeType).toBe("image/png");
  });

  it("--stdio 模式下同样对上游超大文本返回执行头尾截断保护", async () => {
    const hugeText = `STDIO_HEAD_${"测试😀".repeat(1200)}_STDIO_TAIL`;
    const stub = await startUpstreamStub({
      transport: "streamable-http",
      tools: [
        {
          tool: {
            name: "huge_text",
            description: "returns huge text",
            inputSchema: { type: "object", properties: {} },
          },
          handler: () => ({
            content: [{ type: "text", text: hugeText }],
          }),
        },
      ],
    });
    cleanups.push(() => stub.stop());

    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "nexus-stdio-text-trunc-"));
    cleanups.push(() => rmSync(tmpDir, { recursive: true, force: true }));
    const cfgPath = path.join(tmpDir, "config.json");
    writeFileSync(
      cfgPath,
      JSON.stringify({
        root: tmpDir,
        transport: "stdio",
        upstreamMedia: { maxImageMb: 20, maxTotalMb: 128, maxTextKb: 4 },
        upstreams: { big: { url: stub.url } },
      }),
      "utf8",
    );

    const stdioTransport = new StdioClientTransport({
      command: process.execPath,
      args: [path.join(projectRoot, "dist", "index.js"), "--stdio"],
      env: { ...process.env, NEXUS_MCP_CONFIG: cfgPath },
    });
    const stdioClient = new Client({ name: "stdio-trunc-test", version: "1.0.0" });
    await stdioClient.connect(stdioTransport);
    try {
      await stdioClient.listTools();
      const res = await stdioClient.callTool({ name: "big__huge_text", arguments: {} });
      const text = (res.content as Array<{ type: string; text?: string }>)[0]?.text ?? "";
      expect(text.startsWith("STDIO_HEAD_")).toBe(true);
      expect(text.endsWith("_STDIO_TAIL")).toBe(true);
      expect(text).toContain("上游输出过长已截断");
      expect(Buffer.byteLength(text, "utf8")).toBeLessThanOrEqual(4 * 1024);
      expect(Buffer.from(text, "utf8").toString("utf8")).toBe(text);
    } finally {
      await stdioClient.close();
    }
  }, 30_000);
});
