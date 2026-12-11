import { randomUUID } from "node:crypto";
import http from "node:http";
import type { IncomingMessage, Server, ServerResponse } from "node:http";
import { Server as LowLevelServer } from "@modelcontextprotocol/sdk/server/index.js";
import { SSEServerTransport } from "@modelcontextprotocol/sdk/server/sse.js";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import { CallToolRequestSchema, ListToolsRequestSchema } from "@modelcontextprotocol/sdk/types.js";
import type { CallToolResult, Tool } from "@modelcontextprotocol/sdk/types.js";
import { freePort } from "./server.js";

export interface StubToolDef {
  tool: Tool;
  handler: (
    args: Record<string, unknown>,
    ctx: { headers: http.IncomingHttpHeaders; signal: AbortSignal },
  ) => Promise<CallToolResult> | CallToolResult;
}

export interface UpstreamStubOptions {
  transport?: "streamable-http" | "sse";
  tools: StubToolDef[];
  /** 若返回非空，在 listTools 前延迟指定毫秒 */
  listDelayMs?: number;
  /** 每次 listTools 前触发的可选钩子（可用于注入故障或门控在途探针） */
  onListTools?: (callIndex: number) => Promise<void> | void;
  /** 若设为 true，首次收到带 mcp-session-id 的请求后返回 404 模拟上游重启（仅触发一次） */
  expireSessionOnce?: boolean;
  /** 若设为 true，所有请求返回 302 重定向 */
  redirectTo?: string;
}

export interface RunningUpstreamStub {
  url: string;
  port: number;
  receivedHeaders: http.IncomingHttpHeaders[];
  listCalls: number;
  callCount: number;
  setTools(nextTools: StubToolDef[]): void;
  notifyToolsListChanged(): Promise<void>;
  stop(): Promise<void>;
}

/** 启动真实的 @modelcontextprotocol/sdk 本地 HTTP 桩上游（支持 Streamable HTTP 与 SSE） */
export async function startUpstreamStub(options: UpstreamStubOptions): Promise<RunningUpstreamStub> {
  const mode = options.transport ?? "streamable-http";
  const port = await freePort();
  let tools = [...options.tools];
  const receivedHeaders: http.IncomingHttpHeaders[] = [];
  let listCalls = 0;
  let callCount = 0;
  let expiredOnce = false;

  const activeServers = new Set<LowLevelServer>();
  const streamableSessions = new Map<
    string,
    { server: LowLevelServer; transport: StreamableHTTPServerTransport; lastHeaders: http.IncomingHttpHeaders }
  >();
  const sseSessions = new Map<
    string,
    { server: LowLevelServer; transport: SSEServerTransport; lastHeaders: http.IncomingHttpHeaders }
  >();

  function buildLowLevelServer(getHeaders: () => http.IncomingHttpHeaders): LowLevelServer {
    const server = new LowLevelServer(
      { name: "stub-upstream", version: "1.0.0" },
      { capabilities: { tools: { listChanged: true } } },
    );
    server.setRequestHandler(ListToolsRequestSchema, async () => {
      listCalls += 1;
      if (options.onListTools) {
        await options.onListTools(listCalls);
      }
      if (options.listDelayMs && options.listDelayMs > 0) {
        await new Promise((r) => setTimeout(r, options.listDelayMs));
      }
      return { tools: tools.map((t) => t.tool) };
    });
    server.setRequestHandler(CallToolRequestSchema, async (request, extra) => {
      callCount += 1;
      const def = tools.find((t) => t.tool.name === request.params.name);
      if (!def) {
        return {
          content: [{ type: "text", text: `unknown tool ${request.params.name}` }],
          isError: true,
        };
      }
      return await def.handler((request.params.arguments ?? {}) as Record<string, unknown>, {
        headers: getHeaders(),
        signal: extra.signal,
      });
    });
    activeServers.add(server);
    return server;
  }

  async function readJsonBody(req: IncomingMessage): Promise<unknown> {
    const chunks: Buffer[] = [];
    for await (const chunk of req) {
      chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk as string));
    }
    const text = Buffer.concat(chunks).toString("utf8");
    return text ? JSON.parse(text) : undefined;
  }

  const httpServer: Server = http.createServer((req: IncomingMessage, res: ServerResponse) => {
    void (async () => {
      receivedHeaders.push({ ...req.headers });
      if (options.redirectTo) {
        res.writeHead(302, { Location: options.redirectTo });
        res.end();
        return;
      }

      const urlObj = new URL(req.url ?? "/", `http://127.0.0.1:${port}`);

      if (mode === "sse") {
        if (req.method === "GET" && urlObj.pathname === "/sse") {
          let latestHeaders: http.IncomingHttpHeaders = { ...req.headers };
          const transport = new SSEServerTransport("/messages", res);
          const server = buildLowLevelServer(() => latestHeaders);
          sseSessions.set(transport.sessionId, { server, transport, lastHeaders: latestHeaders });
          transport.onclose = () => {
            sseSessions.delete(transport.sessionId);
            activeServers.delete(server);
          };
          await server.connect(transport);
          return;
        }
        if (req.method === "POST" && urlObj.pathname === "/messages") {
          const sid = urlObj.searchParams.get("sessionId") ?? "";
          const entry = sseSessions.get(sid);
          if (!entry) {
            res.writeHead(404).end("session not found");
            return;
          }
          entry.lastHeaders = { ...req.headers };
          const body = await readJsonBody(req);
          await entry.transport.handlePostMessage(req, res, body);
          return;
        }
        res.writeHead(404).end("not found");
        return;
      }

      // Streamable HTTP mode
      if (urlObj.pathname !== "/mcp") {
        res.writeHead(404).end("not found");
        return;
      }

      const sid = typeof req.headers["mcp-session-id"] === "string" ? req.headers["mcp-session-id"] : undefined;

      if (req.method === "POST") {
        const body = await readJsonBody(req);
        const isInit =
          typeof body === "object" &&
          body !== null &&
          (body as { method?: unknown }).method === "initialize";

        if (sid && !isInit) {
          const isToolCall =
            typeof body === "object" &&
            body !== null &&
            (body as { method?: unknown }).method === "tools/call";
          if (options.expireSessionOnce && !expiredOnce && isToolCall) {
            expiredOnce = true;
            const stale = streamableSessions.get(sid);
            if (stale) {
              streamableSessions.delete(sid);
              activeServers.delete(stale.server);
              await stale.server.close().catch(() => undefined);
            }
            res.writeHead(404, { "Content-Type": "application/json" });
            res.end(JSON.stringify({ jsonrpc: "2.0", error: { code: -32002, message: "Session not found" } }));
            return;
          }
          const existing = streamableSessions.get(sid);
          if (!existing) {
            res.writeHead(404, { "Content-Type": "application/json" });
            res.end(JSON.stringify({ jsonrpc: "2.0", error: { code: -32002, message: "Session not found" } }));
            return;
          }
          existing.lastHeaders = { ...req.headers };
          await existing.transport.handleRequest(req, res, body);
          return;
        }

        let currentHeaders: http.IncomingHttpHeaders = { ...req.headers };
        let sessionEntry!: {
          server: LowLevelServer;
          transport: StreamableHTTPServerTransport;
          lastHeaders: http.IncomingHttpHeaders;
        };
        const transport = new StreamableHTTPServerTransport({
          sessionIdGenerator: () => randomUUID(),
          onsessioninitialized: (newSid) => {
            streamableSessions.set(newSid, sessionEntry);
          },
          onsessionclosed: (closedSid) => {
            streamableSessions.delete(closedSid);
          },
        });
        const server = buildLowLevelServer(() => sessionEntry.lastHeaders);
        sessionEntry = { server, transport, lastHeaders: currentHeaders };
        transport.onclose = () => {
          activeServers.delete(server);
        };
        await server.connect(transport);
        await transport.handleRequest(req, res, body);
        return;
      }

      if (req.method === "GET" || req.method === "DELETE") {
        if (!sid) {
          res.writeHead(400).end("missing session id");
          return;
        }
        const existing = streamableSessions.get(sid);
        if (!existing) {
          res.writeHead(404).end("session not found");
          return;
        }
        await existing.transport.handleRequest(req, res);
        return;
      }

      res.writeHead(405).end("method not allowed");
    })().catch((err) => {
      if (!res.headersSent) {
        res.writeHead(500).end(String(err));
      }
    });
  });

  await new Promise<void>((resolve) => httpServer.listen(port, "127.0.0.1", resolve));

  return {
    url: mode === "sse" ? `http://127.0.0.1:${port}/sse` : `http://127.0.0.1:${port}/mcp`,
    port,
    receivedHeaders,
    get listCalls() {
      return listCalls;
    },
    get callCount() {
      return callCount;
    },
    setTools(nextTools: StubToolDef[]) {
      tools = [...nextTools];
    },
    async notifyToolsListChanged() {
      await Promise.allSettled(
        [...activeServers].map((srv) => srv.sendToolListChanged()),
      );
    },
    async stop() {
      for (const srv of [...activeServers]) {
        await srv.close().catch(() => undefined);
      }
      activeServers.clear();
      streamableSessions.clear();
      sseSessions.clear();
      await new Promise<void>((resolve) => {
        httpServer.close(() => resolve());
        httpServer.closeAllConnections();
      });
    },
  };
}
