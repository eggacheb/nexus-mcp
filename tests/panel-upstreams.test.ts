import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { ToolListChangedNotificationSchema } from "@modelcontextprotocol/sdk/types.js";
import { readFileSync, writeFileSync } from "node:fs";
import { startServer } from "./support/server.js";
import type { RunningServer } from "./support/server.js";
import { startUpstreamStub } from "./support/upstreamStub.js";
import type { RunningUpstreamStub } from "./support/upstreamStub.js";

const PANEL_TOKEN = "panel-upstreams-token-9f2a1";
const UPSTREAM_SECRET = "sk-upstream-super-secret-778899";
const UPSTREAM_SECRET_V2 = "sk-upstream-rotated-secret-112233";
const QUERY_SECRET = "qs-secret-token-445566";

interface UpstreamSummaryDto {
  id: string;
  url: string;
  enabled: boolean;
  transport: string;
  headers: Array<{ name: string; hasValue: boolean }>;
  timeoutMs?: number;
  prefix?: string;
  descriptionHint?: string;
  allow?: string[];
  deny?: string[];
  health: string;
  lastSyncedAt: number | null;
  toolCount: number;
  lastError: string | null;
}

interface UpstreamsPayload {
  upstreams: UpstreamSummaryDto[];
  upstreamMedia: { maxImageMb: number; maxTotalMb: number; maxTextKb: number };
  tools: Array<{ name: string; upstreamId: string; originalName: string; description?: string }>;
  running: boolean;
}

async function getUpstreams(server: RunningServer): Promise<{ status: number; headers: Headers; body: UpstreamsPayload }> {
  const res = await fetch(`${server.panelUrl}/api/upstreams`);
  return { status: res.status, headers: res.headers, body: (await res.json()) as UpstreamsPayload };
}

async function postJson(server: RunningServer, pathname: string, body: unknown): Promise<Response> {
  return fetch(`${server.panelUrl}${pathname}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}

async function connectClient(
  url: URL,
  onListChanged?: () => void,
): Promise<{ client: Client; transport: StreamableHTTPClientTransport }> {
  const transport = new StreamableHTTPClientTransport(url, {
    requestInit: { headers: { Authorization: `Bearer ${PANEL_TOKEN}` } },
  });
  const client = new Client({ name: "vitest-panel-upstreams", version: "0.1.0" });
  if (onListChanged) {
    client.setNotificationHandler(ToolListChangedNotificationSchema, () => {
      onListChanged();
    });
  }
  await client.connect(transport);
  return { client, transport };
}

async function waitForCondition(check: () => boolean, timeoutMs = 4_000): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (check()) return true;
    await new Promise((r) => setTimeout(r, 40));
  }
  return check();
}

describe("面板上游 MCP 管理、脱敏契约与增量热加载", () => {
  let server: RunningServer;
  let stubA: RunningUpstreamStub;
  let stubB: RunningUpstreamStub;

  beforeAll(async () => {
    stubA = await startUpstreamStub({
      tools: [
        {
          tool: {
            name: "echo",
            description: "回显文本",
            inputSchema: { type: "object", properties: { msg: { type: "string" } } },
          },
          handler: async (args) => ({ content: [{ type: "text", text: `alpha:${String(args.msg ?? "")}` }] }),
        },
        {
          tool: {
            name: "secret_op",
            description: "受过滤控制的敏感工具",
            inputSchema: { type: "object", properties: {} },
          },
          handler: async () => ({ content: [{ type: "text", text: "secret-ok" }] }),
        },
      ],
    });

    stubB = await startUpstreamStub({
      tools: [
        {
          tool: {
            name: "ping",
            description: "健康探针",
            inputSchema: { type: "object", properties: {} },
          },
          handler: async () => ({ content: [{ type: "text", text: "beta:pong" }] }),
        },
      ],
    });

    server = await startServer({ token: PANEL_TOKEN });
  }, 30_000);

  afterAll(async () => {
    await server?.stop();
    await stubA?.stop();
    await stubB?.stop();
  });

  it("面板页面包含上游 MCP 卡片且脚本合法，GET /api/upstreams 返回 no-store", async () => {
    const html = await (await fetch(server.panelUrl)).text();
    expect(html).toContain('data-block="upstreams"');
    expect(html).toContain('id="upstreams-list"');
    expect(html).toContain('id="up-hint"');
    const script = /<script>([\s\S]*?)<\/script>/.exec(html);
    expect(script).not.toBeNull();
    expect(() => new Function(script?.[1] ?? "")).not.toThrow();

    const initial = await getUpstreams(server);
    expect(initial.status).toBe(200);
    expect(initial.headers.get("cache-control")).toBe("no-store");
    expect(initial.body.upstreams).toEqual([]);
    expect(initial.body.upstreamMedia).toEqual({ maxImageMb: 20, maxTotalMb: 128, maxTextKb: 64 });
    expect(initial.body.running).toBe(true);
  });

  it("拒绝非法上游配置、保留头与新建态空头值，且不污染磁盘", async () => {
    const beforeDisk = readFileSync(server.configPath, "utf8");
    const badCases: Array<[string, Record<string, unknown>]> = [
      ["非回环明文 http", { id: "bad1", url: "http://example.com/mcp" }],
      ["域名伪造 localhost.evil.com", { id: "bad2", url: "http://localhost.evil.com/mcp" }],
      ["内嵌凭据 URL", { id: "bad3", url: "https://user:pass@example.com/mcp" }],
      ["非法 ID", { id: "bad id!", url: stubA.url }],
      ["保留头 Host", { id: "bad4", url: stubA.url, headers: { Host: "evil.test" } }],
      ["保留头 mcp-session-id", { id: "bad5", url: stubA.url, headers: { "Mcp-Session-Id": "abc" } }],
      ["新建态空头值", { id: "bad6", url: stubA.url, headers: { "X-Api-Key": "" } }],
    ];

    for (const [label, body] of badCases) {
      const res = await postJson(server, "/api/upstreams/create", body);
      expect(res.status, label).toBe(400);
    }

    // 非法内存上限同样原子拒绝
    for (const badMedia of [
      { maxImageMb: 0, maxTotalMb: 128 },
      { maxImageMb: 41, maxTotalMb: 128 },
      { maxImageMb: 30, maxTotalMb: 20 },
      { maxImageMb: 10, maxTotalMb: 600 },
      { maxImageMb: 10, maxTotalMb: 128, maxTextKb: 2 },
      { maxImageMb: 10, maxTotalMb: 128, maxTextKb: 2048 },
    ]) {
      const res = await postJson(server, "/api/upstreams/media-limits", badMedia);
      expect(res.status).toBe(400);
    }

    expect(readFileSync(server.configPath, "utf8")).toBe(beforeDisk);
  });

  it(
    "增删改、密文与查询串掩码、增量热加载不断会话、list_changed 扇出与日志脱敏",
    async () => {
      let listChangedCount = 0;
      const { client, transport } = await connectClient(server.mcpUrl, () => {
        listChangedCount += 1;
      });
      const activeSid = transport.sessionId;
      expect(activeSid).toBeTruthy();

      try {
        // 1) 新建带查询串与 Authorization / X-Custom 头的上游
        const urlWithQuery = `${stubA.url}?apiKey=${QUERY_SECRET}&mode=fast`;
        const created = await postJson(server, "/api/upstreams/create", {
          id: "alpha",
          url: urlWithQuery,
          transport: "streamable-http",
          headers: {
            Authorization: `Bearer ${UPSTREAM_SECRET}`,
            "X-Custom-Key": "custom-secret-val-999",
          },
        });
        expect(created.status).toBe(200);
        const createdBody = (await created.json()) as UpstreamsPayload;
        const rawText = JSON.stringify(createdBody);
        // 严禁回显任何 header 明文或查询串密钥
        expect(rawText).not.toContain(UPSTREAM_SECRET);
        expect(rawText).not.toContain("custom-secret-val-999");
        expect(rawText).not.toContain(QUERY_SECRET);

        const alphaSummary = createdBody.upstreams.find((u) => u.id === "alpha");
        expect(alphaSummary).toBeDefined();
        expect(alphaSummary?.url).toBe(`${stubA.url}?apiKey=***&mode=***`);
        expect(alphaSummary?.headers).toEqual([
          { name: "Authorization", hasValue: true },
          { name: "X-Custom-Key", hasValue: true },
        ]);
        expect(alphaSummary?.health).toBe("ready");
        expect(alphaSummary?.toolCount).toBe(2);
        expect(typeof alphaSummary?.lastSyncedAt).toBe("number");

        // 活跃下游会话未断且收到 list_changed
        expect(await waitForCondition(() => listChangedCount >= 1)).toBe(true);
        const listed1 = await client.listTools();
        const names1 = listed1.tools.map((t) => t.name);
        expect(names1).toContain("alpha__echo");
        expect(names1).toContain("alpha__secret_op");
        expect(transport.sessionId).toBe(activeSid);
        expect(stubA.receivedHeaders.some((h) => h["authorization"] === `Bearer ${UPSTREAM_SECRET}`)).toBe(true);

        // 2) 编辑态契约：回传脱敏 URL 不破坏原查询串；headers 留空保原值、新值覆盖、null 删除
        const countBeforeRouteEdit = listChangedCount;
        const updated1 = await postJson(server, "/api/upstreams/update", {
          id: "alpha",
          url: `${stubA.url}?apiKey=***&mode=***`,
          prefix: "alp",
          deny: ["secret_*"],
          headers: {
            Authorization: "", // 留空保原值
            "X-Custom-Key": null, // 显式 null 删除
          },
        });
        expect(updated1.status).toBe(200);
        const diskAfterUpdate1 = JSON.parse(readFileSync(server.configPath, "utf8")) as {
          upstreams: Record<string, { url: string; headers?: Record<string, string>; prefix?: string; deny?: string[] }>;
        };
        expect(diskAfterUpdate1.upstreams.alpha?.url).toBe(urlWithQuery);
        expect(diskAfterUpdate1.upstreams.alpha?.headers).toEqual({
          Authorization: `Bearer ${UPSTREAM_SECRET}`,
        });

        // prefix/deny 变更触发 list_changed 且原地重建路由不断会话
        expect(await waitForCondition(() => listChangedCount > countBeforeRouteEdit)).toBe(true);
        const listed2 = await client.listTools();
        const names2 = listed2.tools.map((t) => t.name);
        expect(names2).toContain("alp__echo");
        expect(names2).not.toContain("alpha__echo");
        expect(names2).not.toContain("alp__secret_op");

        // 3) 仅改 timeoutMs：不触发 list_changed 且不断会话
        const countBeforeTimeout = listChangedCount;
        const updatedTimeout = await postJson(server, "/api/upstreams/update", {
          id: "alpha",
          timeoutMs: 12_000,
        });
        expect(updatedTimeout.status).toBe(200);
        await new Promise((r) => setTimeout(r, 200));
        expect(listChangedCount).toBe(countBeforeTimeout);

        // 4) 轮换 Authorization 密钥（覆盖写入）
        const rotated = await postJson(server, "/api/upstreams/update", {
          id: "alpha",
          headers: { Authorization: `Bearer ${UPSTREAM_SECRET_V2}` },
        });
        expect(rotated.status).toBe(200);
        const callAfterRotate = await client.callTool({ name: "alp__echo", arguments: { msg: "hi" } });
        expect(callAfterRotate.isError).not.toBe(true);
        expect(stubA.receivedHeaders.some((h) => h["authorization"] === `Bearer ${UPSTREAM_SECRET_V2}`)).toBe(true);

        // 5) 停用上游 → 工具数清零，对禁用上游手动刷新返回 409 Conflict
        const toggledOff = await postJson(server, "/api/upstreams/toggle", { id: "alpha", enabled: false });
        expect(toggledOff.status).toBe(200);
        const offBody = (await toggledOff.json()) as UpstreamsPayload;
        const offItem = offBody.upstreams.find((u) => u.id === "alpha");
        expect(offItem?.enabled).toBe(false);
        expect(offItem?.health).toBe("disconnected");
        expect(offItem?.toolCount).toBe(0);

        const refreshDisabled = await postJson(server, "/api/upstreams/refresh", { id: "alpha" });
        expect(refreshDisabled.status).toBe(409);

        // 6) 热修改 upstreamMedia 上限：写盘生效且不断会话
        const mediaRes = await postJson(server, "/api/upstreams/media-limits", {
          maxImageMb: 12,
          maxTotalMb: 64,
        });
        expect(mediaRes.status).toBe(200);
        const mediaBody = (await mediaRes.json()) as UpstreamsPayload;
        expect(mediaBody.upstreamMedia).toEqual({ maxImageMb: 12, maxTotalMb: 64, maxTextKb: 64 });
        expect(transport.sessionId).toBe(activeSid);

        // 6.5) descriptionHint 保存、回显、修改与清空
        const hintSaved = await postJson(server, "/api/upstreams/update", {
          id: "alpha",
          descriptionHint: "运行在本机宿主机环境",
        });
        expect(hintSaved.status).toBe(200);
        const hintSavedBody = (await hintSaved.json()) as UpstreamsPayload;
        expect(hintSavedBody.upstreams.find((u) => u.id === "alpha")?.descriptionHint).toBe("运行在本机宿主机环境");

        const hintCleared = await postJson(server, "/api/upstreams/update", {
          id: "alpha",
          descriptionHint: null,
        });
        expect(hintCleared.status).toBe(200);
        const hintClearedBody = (await hintCleared.json()) as UpstreamsPayload;
        expect(hintClearedBody.upstreams.find((u) => u.id === "alpha")?.descriptionHint).toBeUndefined();
        const diskAfterHintClear = JSON.parse(readFileSync(server.configPath, "utf8")) as {
          upstreams: Record<string, Record<string, unknown>>;
        };
        expect("descriptionHint" in (diskAfterHintClear.upstreams.alpha ?? {})).toBe(false);

        // 7) 删除上游：磁盘彻底清键，活跃会话保持正常
        const deleted = await postJson(server, "/api/upstreams/delete", { id: "alpha" });
        expect(deleted.status).toBe(200);
        const diskAfterDelete = JSON.parse(readFileSync(server.configPath, "utf8")) as Record<string, unknown>;
        expect(diskAfterDelete.upstreams).toBeUndefined();

        // 8) /api/logs 全程脱敏：绝不泄露上游密钥、查询串密钥或 Authorization 字样
        const logsRes = await fetch(`${server.panelUrl}/api/logs?limit=200`);
        expect(logsRes.status).toBe(200);
        const logsText = ((await logsRes.json()) as { lines: string[] }).lines.join("\n");
        expect(logsText).not.toContain(UPSTREAM_SECRET);
        expect(logsText).not.toContain(UPSTREAM_SECRET_V2);
        expect(logsText).not.toContain(QUERY_SECRET);
        expect(logsText).not.toContain("custom-secret-val-999");
        expect(logsText.toLowerCase()).not.toContain("authorization");
      } finally {
        await transport.terminateSession().catch(() => undefined);
        await client.close().catch(() => undefined);
      }
    },
    30_000,
  );

  it(
    "停服态 CRUD 落盘不建连、刷新返 409；运行态 /api/service reload 增量热加载不断会话且并发锁无竞态",
    async () => {
      // 1) 停服态契约
      const stopRes = await postJson(server, "/api/service", { action: "stop" });
      expect(stopRes.status).toBe(200);

      try {
        const createdStopped = await postJson(server, "/api/upstreams/create", {
          id: "beta",
          url: stubB.url,
          enabled: true,
        });
        expect(createdStopped.status).toBe(200);
        const stoppedBody = (await createdStopped.json()) as UpstreamsPayload;
        expect(stoppedBody.running).toBe(false);
        const betaStopped = stoppedBody.upstreams.find((u) => u.id === "beta");
        expect(betaStopped?.health).toBe("disconnected");
        expect(betaStopped?.toolCount).toBe(0);

        const refreshStopped = await postJson(server, "/api/upstreams/refresh", { id: "beta" });
        expect(refreshStopped.status).toBe(409);
      } finally {
        const startRes = await postJson(server, "/api/service", { action: "start" });
        expect(startRes.status).toBe(200);
      }

      // 2) 运行态手动刷新 + 通过 config.json + POST /api/service { action: "reload" } 增量热加载不断会话
      const { client, transport } = await connectClient(server.mcpUrl);
      try {
        const refreshOk = await postJson(server, "/api/upstreams/refresh", { id: "beta" });
        expect(refreshOk.status).toBe(200);
        const refreshedBody = (await refreshOk.json()) as UpstreamsPayload;
        expect(refreshedBody.upstreams.find((u) => u.id === "beta")?.health).toBe("ready");
        expect(refreshedBody.upstreams.find((u) => u.id === "beta")?.toolCount).toBe(1);

        // 直接改磁盘 config.json 新增 alpha 上游，再调 reload：不重启监听、不断活跃会话
        const disk = JSON.parse(readFileSync(server.configPath, "utf8")) as Record<string, unknown>;
        const upstreams = (disk.upstreams ?? {}) as Record<string, unknown>;
        upstreams.alpha = { url: stubA.url, enabled: true, transport: "streamable-http" };
        writeFileSync(server.configPath, JSON.stringify({ ...disk, upstreams }, null, 2), "utf8");

        const reloadRes = await postJson(server, "/api/service", { action: "reload" });
        expect(reloadRes.status).toBe(200);
        const statusAfterReload = (await reloadRes.json()) as { service: { sessions: number } };
        expect(statusAfterReload.service.sessions).toBeGreaterThanOrEqual(1);

        const listedAfterReload = await client.listTools();
        const toolNames = listedAfterReload.tools.map((t) => t.name);
        expect(toolNames).toContain("beta__ping");
        expect(toolNames).toContain("alpha__echo");

        // 3) 并发写锁压测：同时发 reload、update、settings，全部应串行收敛无 500
        const [r1, r2, r3] = await Promise.all([
          postJson(server, "/api/upstreams/update", { id: "beta", timeoutMs: 15_000 }),
          postJson(server, "/api/service", { action: "reload" }),
          postJson(server, "/api/settings", { defaultTimeoutMs: 45_000 }),
        ]);
        expect(r1.status).toBe(200);
        expect(r2.status).toBe(200);
        expect(r3.status).toBe(200);
      } finally {
        await transport.terminateSession().catch(() => undefined);
        await client.close().catch(() => undefined);
        await postJson(server, "/api/upstreams/delete", { id: "alpha" }).catch(() => undefined);
        await postJson(server, "/api/upstreams/delete", { id: "beta" }).catch(() => undefined);
      }
    },
    40_000,
  );

  it(
    "面板写接口受 blockUnsafeWrite 保护且 lastError 对密钥与 Authorization 字样脱敏",
    async () => {
      // 1) 跨站 Origin -> 403
      const crossOrigin = await fetch(`${server.panelUrl}/api/upstreams/create`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          origin: "https://evil.example",
        },
        body: JSON.stringify({ id: "evil", url: stubA.url }),
      });
      expect(crossOrigin.status).toBe(403);

      // 2) 非 JSON Content-Type -> 415
      const badContentType = await fetch(`${server.panelUrl}/api/upstreams/create`, {
        method: "POST",
        headers: {
          "content-type": "text/plain",
        },
        body: "id=evil",
      });
      expect(badContentType.status).toBe(415);

      // 3) 上游连接失败返回含 Bearer / Authorization / query secret 的错误信息时，lastError 必须完全脱敏
      const http = await import("node:http");
      const errServer = http.createServer((_req, res) => {
        res.statusCode = 401;
        res.setHeader("content-type", "text/plain");
        res.end("Authorization failed for Bearer super-secret-upstream-token-999");
      });
      await new Promise<void>((resolve) => errServer.listen(0, "127.0.0.1", () => resolve()));
      const errAddr = errServer.address();
      if (!errAddr || typeof errAddr === "string") {
        throw new Error("failed to bind error server");
      }
      const errUrl = `http://127.0.0.1:${errAddr.port}/mcp?api_key=query-secret-888`;

      try {
        const created = await postJson(server, "/api/upstreams/create", {
          id: "err-upstream",
          url: errUrl,
          enabled: true,
          timeoutMs: 3_000,
        });
        expect(created.status).toBe(200);
        const body = (await created.json()) as UpstreamsPayload;
        const raw = JSON.stringify(body);
        expect(raw).not.toContain("super-secret-upstream-token-999");
        expect(raw).not.toContain("query-secret-888");
        expect(raw.toLowerCase()).not.toContain("authorization");

        const entry = body.upstreams.find((u) => u.id === "err-upstream");
        expect(entry?.lastError).toBeTruthy();
        expect(entry?.lastError?.toLowerCase()).not.toContain("authorization");
        expect(entry?.lastError).not.toContain("super-secret-upstream-token-999");
        expect(entry?.lastError).not.toContain("query-secret-888");

        const listed = await fetch(`${server.panelUrl}/api/upstreams`);
        expect(listed.status).toBe(200);
        const listedRaw = await listed.text();
        expect(listedRaw).not.toContain("super-secret-upstream-token-999");
        expect(listedRaw).not.toContain("query-secret-888");
        expect(listedRaw.toLowerCase()).not.toContain("authorization");
      } finally {
        await postJson(server, "/api/upstreams/delete", { id: "err-upstream" }).catch(() => undefined);
        await new Promise<void>((resolve) => errServer.close(() => resolve()));
      }
    },
    30_000,
  );

  it(
    "上游非标准名称查询串凭据在错误文本回显完整 URL 时，lastError、面板接口响应与日志均不泄露明文",
    async () => {
      const http = await import("node:http");
      const sigSecret = "custom-sig-secret-777";
      const authSecret = "my-auth-val-888";
      const encodedSigSecret = "custom+sig/secret=777";
      const errServer = http.createServer((req, res) => {
        res.statusCode = 401;
        res.setHeader("content-type", "text/plain");
        res.end(
          `upstream rejected request http://127.0.0.1${req.url ?? ""} raw=${encodedSigSecret} sig=${sigSecret} auth=${authSecret}`,
        );
      });
      await new Promise<void>((resolve) => errServer.listen(0, "127.0.0.1", () => resolve()));
      const errAddr = errServer.address();
      if (!errAddr || typeof errAddr === "string") {
        throw new Error("failed to bind custom-query error server");
      }
      const errUrl = `http://127.0.0.1:${errAddr.port}/mcp?sig=${sigSecret}&auth=${authSecret}&enc=${encodeURIComponent(encodedSigSecret)}`;

      try {
        const created = await postJson(server, "/api/upstreams/create", {
          id: "err-custom-qs",
          url: errUrl,
          enabled: true,
          timeoutMs: 3_000,
        });
        expect(created.status).toBe(200);
        const body = (await created.json()) as UpstreamsPayload;
        const createdRaw = JSON.stringify(body);
        for (const leaked of [sigSecret, authSecret, encodedSigSecret, encodeURIComponent(encodedSigSecret)]) {
          expect(createdRaw).not.toContain(leaked);
        }

        const entry = body.upstreams.find((u) => u.id === "err-custom-qs");
        expect(entry?.lastError).toBeTruthy();
        for (const leaked of [sigSecret, authSecret, encodedSigSecret, encodeURIComponent(encodedSigSecret)]) {
          expect(entry?.lastError).not.toContain(leaked);
        }

        const listed = await fetch(`${server.panelUrl}/api/upstreams`);
        expect(listed.status).toBe(200);
        const listedRaw = await listed.text();
        for (const leaked of [sigSecret, authSecret, encodedSigSecret, encodeURIComponent(encodedSigSecret)]) {
          expect(listedRaw).not.toContain(leaked);
        }

        const logsRes = await fetch(`${server.panelUrl}/api/logs?limit=200`);
        expect(logsRes.status).toBe(200);
        const logsText = ((await logsRes.json()) as { lines: string[] }).lines.join("\n");
        for (const leaked of [sigSecret, authSecret, encodedSigSecret, encodeURIComponent(encodedSigSecret)]) {
          expect(logsText).not.toContain(leaked);
        }
      } finally {
        await postJson(server, "/api/upstreams/delete", { id: "err-custom-qs" }).catch(() => undefined);
        await new Promise<void>((resolve) => errServer.close(() => resolve()));
      }
    },
    30_000,
  );

  it("面板前端在上游表单提交前拦截新增空值请求头并提示错误", async () => {
    const res = await fetch(`${server.panelUrl}/`);
    expect(res.status).toBe(200);
    const html = await res.text();
    expect(html).toContain('row.dataset.existing === "0" && v === ""');
    expect(html).toContain("新增请求头的值不能为空");
  }, 15_000);
});
