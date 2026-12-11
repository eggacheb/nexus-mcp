import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { loadConfig, saveConfig } from "../src/config.js";
import {
  collectConfigSecrets,
  configureLogger,
  redactText,
  sanitizeErrorText,
  sanitizeUrlForLog,
} from "../src/log.js";
import { createDirectFetch, createNoRedirectFetch, isLoopbackUrl } from "../src/proxy.js";

const tempDirs: string[] = [];
const savedConfigEnv = process.env.NEXUS_MCP_CONFIG;

function makeTempConfig(obj: Record<string, unknown>): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nexus-upstream-cfg-"));
  tempDirs.push(dir);
  const cfgPath = path.join(dir, "config.json");
  writeFileSync(cfgPath, JSON.stringify({ root: dir, transport: "http", ...obj }, null, 2), "utf8");
  process.env.NEXUS_MCP_CONFIG = cfgPath;
  return cfgPath;
}

afterEach(() => {
  if (savedConfigEnv === undefined) delete process.env.NEXUS_MCP_CONFIG;
  else process.env.NEXUS_MCP_CONFIG = savedConfigEnv;
  configureLogger({ getSecret: () => "", getSecrets: () => [] });
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("上游配置校验与持久化", () => {
  it("合法 upstreams 配置可正常加载，saveConfig 整块覆盖并彻底删除已移除的上游", () => {
    const cfgPath = makeTempConfig({
      unknownExtraKey: "keep-me",
      upstreams: {
        markitdown: {
          url: "http://127.0.0.1:3001/mcp",
          transport: "streamable-http",
          headers: { "X-Api-Key": "secret-key-12345" },
          allow: ["convert_*"],
          deny: ["convert_dangerous"],
        },
        mcphub: {
          url: "https://hub.example.com/mcp/dev",
          enabled: false,
          transport: "sse",
          prefix: "",
          timeoutMs: 12_000,
        },
      },
    });

    const cfg = loadConfig();
    expect(cfg.upstreams?.markitdown?.url).toBe("http://127.0.0.1:3001/mcp");
    expect(cfg.upstreams?.markitdown?.enabled).toBe(true);
    expect(cfg.upstreams?.markitdown?.transport).toBe("streamable-http");
    expect(cfg.upstreams?.markitdown?.timeoutMs).toBeUndefined();
    expect(cfg.upstreams?.mcphub?.prefix).toBe("");
    expect(cfg.upstreams?.mcphub?.enabled).toBe(false);
    expect(cfg.upstreams?.mcphub?.timeoutMs).toBe(12_000);

    // 移除单个上游并保存
    delete cfg.upstreams!.mcphub;
    saveConfig(cfg);
    const saved1 = JSON.parse(readFileSync(cfgPath, "utf8")) as Record<string, unknown>;
    expect(saved1.unknownExtraKey).toBe("keep-me");
    expect(Object.keys(saved1.upstreams as Record<string, unknown>)).toEqual(["markitdown"]);

    // 全部移除后磁盘不应残留 upstreams 键
    delete cfg.upstreams;
    saveConfig(cfg);
    const saved2 = JSON.parse(readFileSync(cfgPath, "utf8")) as Record<string, unknown>;
    expect(saved2.unknownExtraKey).toBe("keep-me");
    expect("upstreams" in saved2).toBe(false);
  });

  it("拒绝非法 upstreamId、非回环明文 http、伪造回环域名、内嵌凭据、非法 headers 与非法 prefix", () => {
    // 非法 upstreamId
    makeTempConfig({ upstreams: { "bad.id": { url: "https://a.example.com/mcp" } } });
    expect(() => loadConfig()).toThrow(/upstreamId|名称|只允许/);

    // 非回环明文 http
    makeTempConfig({ upstreams: { remote: { url: "http://example.com/mcp" } } });
    expect(() => loadConfig()).toThrow(/https|回环|协议/);

    // 伪造回环域名 http://localhost.evil.com
    makeTempConfig({ upstreams: { spoof: { url: "http://localhost.evil.com/mcp" } } });
    expect(() => loadConfig()).toThrow(/https|回环|协议/);

    // 拒绝内嵌凭据
    makeTempConfig({ upstreams: { cred: { url: "https://user:pass@example.com/mcp" } } });
    expect(() => loadConfig()).toThrow(/凭据|username|password/);

    // 拒绝非 http/https 协议
    makeTempConfig({ upstreams: { file: { url: "file:///etc/passwd" } } });
    expect(() => loadConfig()).toThrow(/https|回环|协议/);

    // 拒绝大小写冲突的 header 键
    makeTempConfig({
      upstreams: {
        dup: {
          url: "http://127.0.0.1:3001/mcp",
          headers: { "X-Token": "abc12345", "x-token": "def67890" },
        },
      },
    });
    expect(() => loadConfig()).toThrow(/重复|冲突/);

    // 拒绝协议保留头
    makeTempConfig({
      upstreams: {
        reserved: {
          url: "http://127.0.0.1:3001/mcp",
          headers: { "Mcp-Session-Id": "evil" },
        },
      },
    });
    expect(() => loadConfig()).toThrow(/保留|禁止/);

    // 拒绝含换行的 header 值
    makeTempConfig({
      upstreams: {
        crlf: {
          url: "http://127.0.0.1:3001/mcp",
          headers: { "X-Custom": "abc\r\nInjected: 1" },
        },
      },
    });
    expect(() => loadConfig()).toThrow(/非法|打印|换行/);

    // 拒绝超过 24 字符的 prefix 或清洗后为空的非空 prefix
    makeTempConfig({
      upstreams: {
        longp: { url: "http://127.0.0.1:3001/mcp", prefix: "a".repeat(25) },
      },
    });
    expect(() => loadConfig()).toThrow(/prefix|24/);

    makeTempConfig({
      upstreams: {
        emptyp: { url: "http://127.0.0.1:3001/mcp", prefix: "!!!" },
      },
    });
    expect(() => loadConfig()).toThrow(/prefix|清洗/);
  });
});

describe("isLoopbackUrl / createDirectFetch / createNoRedirectFetch", () => {
  it("严格识别回环地址并拒绝伪造域名", () => {
    expect(isLoopbackUrl("http://127.0.0.1:3000/mcp")).toBe(true);
    expect(isLoopbackUrl("http://localhost:3000/mcp")).toBe(true);
    expect(isLoopbackUrl("http://[::1]:3000/mcp")).toBe(true);
    expect(isLoopbackUrl("http://localhost.evil.com/mcp")).toBe(false);
    expect(isLoopbackUrl("https://127.0.0.1.evil.com/mcp")).toBe(false);
    expect(isLoopbackUrl("https://example.com/mcp")).toBe(false);
  });

  it("createDirectFetch 支持本机流式响应、AbortSignal 中止并拒绝 HTTP 30x 重定向", async () => {
    const server = http.createServer((req, res) => {
      if (req.url === "/redirect") {
        res.writeHead(302, { Location: "https://evil.example.com/" });
        res.end();
        return;
      }
      if (req.url === "/stream") {
        res.writeHead(200, { "Content-Type": "text/event-stream" });
        res.write("data: hello\n\n");
        const timer = setTimeout(() => {
          res.write("data: world\n\n");
          res.end();
        }, 5_000);
        req.on("close", () => clearTimeout(timer));
        return;
      }
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: true }));
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as { port: number }).port;

    try {
      const directFetch = createDirectFetch();
      const okRes = await directFetch(`http://127.0.0.1:${port}/ok`);
      expect(okRes.status).toBe(200);
      expect(await okRes.json()).toEqual({ ok: true });

      // 302 重定向必须被拒绝
      await expect(directFetch(`http://127.0.0.1:${port}/redirect`)).rejects.toThrow(/重定向|302/);

      // createNoRedirectFetch 同样拒绝 302
      const noRedirectFetch = createNoRedirectFetch();
      await expect(noRedirectFetch(`http://127.0.0.1:${port}/redirect`)).rejects.toThrow(/redirect|重定向|302|fetch failed/i);

      // AbortSignal 中止流式请求
      const controller = new AbortController();
      const streamRes = await directFetch(`http://127.0.0.1:${port}/stream`, {
        signal: controller.signal,
      });
      const reader = streamRes.body!.getReader();
      const first = await reader.read();
      expect(new TextDecoder().decode(first.value)).toContain("hello");
      controller.abort();
      await expect(reader.read()).rejects.toThrow();
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  });
});

describe("上游密钥脱敏与日志安全边界", () => {
  it("动态收集上游敏感头与 Bearer 裸令牌，按长度降序脱敏，跳过短值与非凭证头，并剥离 URL 查询串与 Authorization 字样", () => {
    makeTempConfig({
      token: "main-token-abcdef",
      upstreams: {
        svc: {
          url: "https://api.example.com/mcp?api_key=secret-qs",
          headers: {
            Authorization: "Bearer super-secret-upstream-token-999",
            "X-Api-Key": "short", // < 6 字符，不纳入全局脱敏
            "X-Long-Key": "long-upstream-key-xyz",
            "User-Agent": "custom-agent-123456", // 非凭证头跳过
          },
        },
      },
    });
    const cfg = loadConfig();
    const secrets = collectConfigSecrets(cfg);
    expect(secrets).toContain("main-token-abcdef");
    expect(secrets).toContain("super-secret-upstream-token-999");
    expect(secrets).toContain("long-upstream-key-xyz");
    expect(secrets).not.toContain("short");
    expect(secrets).not.toContain("custom-agent-123456");

    configureLogger({ getSecrets: () => collectConfigSecrets(cfg) });
    const redacted = redactText(
      "fail token=super-secret-upstream-token-999 key=long-upstream-key-xyz main=main-token-abcdef",
    );
    expect(redacted).not.toContain("super-secret-upstream-token-999");
    expect(redacted).not.toContain("long-upstream-key-xyz");
    expect(redacted).not.toContain("main-token-abcdef");

    expect(sanitizeUrlForLog("https://api.example.com/mcp?api_key=secret-qs#frag")).toBe(
      "https://api.example.com/mcp",
    );

    const safeErr = sanitizeErrorText("Upstream rejected Authorization header");
    expect(safeErr.toLowerCase()).not.toContain("authorization");
  });

  it("collectConfigSecrets 与 redactText 覆盖上游 URL 非标准查询串凭据（含原始值与 URL 编码值）并跳过短值", () => {
    const sigRaw = "custom-sig-secret-777";
    const authRaw = "my-auth-val-888";
    const specialRaw = "sig+val/secret=999";
    const specialEncoded = encodeURIComponent(specialRaw);

    const cfg = {
      upstreams: {
        svc: {
          url: `https://api.example.com/mcp?sig=${sigRaw}&auth=${authRaw}&enc=${specialEncoded}&mode=fast`,
        },
      },
    };
    const secrets = collectConfigSecrets(cfg);
    expect(secrets).toContain(sigRaw);
    expect(secrets).toContain(authRaw);
    expect(secrets).toContain(specialRaw);
    expect(secrets).toContain(specialEncoded);
    expect(secrets).not.toContain("fast");

    configureLogger({ getSecrets: () => collectConfigSecrets(cfg) });
    const redacted = redactText(
      `connect failed https://api.example.com/mcp?sig=${sigRaw}&auth=${authRaw}&enc=${specialEncoded} raw=${specialRaw} mode=fast`,
    );
    expect(redacted).not.toContain(sigRaw);
    expect(redacted).not.toContain(authRaw);
    expect(redacted).not.toContain(specialRaw);
    expect(redacted).not.toContain(specialEncoded);
    expect(redacted).toContain("mode=fast");
  });

  it("collectConfigSecrets 补齐未解码原始查询串值：含 + 与小写百分号编码的非标准参数完整脱敏", () => {
    const rawQueryVal = "abc+def%2f123456";
    const rawUrl = `https://api.example.com/mcp?sig=${rawQueryVal}`;
    const cfg = {
      upstreams: {
        svc: { url: rawUrl },
      },
    };
    const secrets = collectConfigSecrets(cfg);
    expect(secrets).toContain(rawQueryVal);

    configureLogger({ getSecrets: () => secrets });
    const redacted = redactText(`upstream failed for ${rawUrl}`);
    expect(redacted).not.toContain(rawQueryVal);
    expect(redacted).toContain("https://api.example.com/mcp?sig=***");
  });

  it("headers 配额校验拦截超过 32 头、单值 > 4096 字节与总计 > 16 KiB", () => {
    const tooMany: Record<string, string> = {};
    for (let i = 0; i < 33; i++) tooMany[`X-H-${i}`] = "v";
    makeTempConfig({ upstreams: { a: { url: "https://example.com/mcp", headers: tooMany } } });
    expect(() => loadConfig()).toThrow(/32/);

    makeTempConfig({
      upstreams: { a: { url: "https://example.com/mcp", headers: { "X-Big": "a".repeat(4097) } } },
    });
    expect(() => loadConfig()).toThrow(/4096/);

    makeTempConfig({
      upstreams: { a: { url: "https://example.com/mcp", headers: { "X-Chunk-0": "b".repeat(3500), "X-Chunk-1": "b".repeat(3500), "X-Chunk-2": "b".repeat(3500), "X-Chunk-3": "b".repeat(3500), "X-Chunk-4": "b".repeat(3500), "X-Chunk-5": "b".repeat(3500) } } },
    });
    expect(() => loadConfig()).toThrow(/16384|16 KiB/);
  });

  it("upstreamMedia.maxTextKb 缺省默认 64 KiB，校验 4..1024 整数范围并支持持久化", () => {
    makeTempConfig({});
    const defaultCfg = loadConfig();
    expect(defaultCfg.upstreamMedia).toBeUndefined();

    const cfgPath = makeTempConfig({
      upstreamMedia: { maxImageMb: 10, maxTotalMb: 64, maxTextKb: 16 },
    });
    const cfg = loadConfig();
    expect(cfg.upstreamMedia?.maxTextKb).toBe(16);
    saveConfig(cfg);
    const saved = JSON.parse(readFileSync(cfgPath, "utf8")) as { upstreamMedia?: { maxTextKb?: number } };
    expect(saved.upstreamMedia?.maxTextKb).toBe(16);

    for (const bad of [0, 3, 1025, 12.5, "64"]) {
      makeTempConfig({ upstreamMedia: { maxTextKb: bad } });
      expect(() => loadConfig(), `bad maxTextKb=${String(bad)}`).toThrow(/maxTextKb|4\.\.1024|整数/);
    }
  });

  it("upstreams.<id>.descriptionHint 支持 trim、最长 200 字符校验，空串视为未配置并清理", () => {
    const cfgPath = makeTempConfig({
      upstreams: {
        win: {
          url: "http://127.0.0.1:3001/mcp",
          descriptionHint: "  运行在本机 Windows，路径相对宿主机  ",
        },
        blank: {
          url: "http://127.0.0.1:3002/mcp",
          descriptionHint: "   ",
        },
      },
    });
    const cfg = loadConfig();
    expect(cfg.upstreams?.win?.descriptionHint).toBe("运行在本机 Windows，路径相对宿主机");
    expect(cfg.upstreams?.blank?.descriptionHint).toBeUndefined();

    saveConfig(cfg);
    const saved = JSON.parse(readFileSync(cfgPath, "utf8")) as {
      upstreams: Record<string, Record<string, unknown>>;
    };
    expect(saved.upstreams.win?.descriptionHint).toBe("运行在本机 Windows，路径相对宿主机");
    expect("descriptionHint" in (saved.upstreams.blank ?? {})).toBe(false);

    makeTempConfig({
      upstreams: {
        tooLong: { url: "http://127.0.0.1:3003/mcp", descriptionHint: "字".repeat(201) },
      },
    });
    expect(() => loadConfig()).toThrow(/descriptionHint|200/);

    makeTempConfig({
      upstreams: {
        badType: { url: "http://127.0.0.1:3004/mcp", descriptionHint: 123 },
      },
    });
    expect(() => loadConfig()).toThrow(/descriptionHint|字符串/);
  });
});
