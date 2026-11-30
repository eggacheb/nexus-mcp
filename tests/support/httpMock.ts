import { EventEmitter } from "node:events";
import type { IncomingMessage, ServerResponse } from "node:http";
import { Readable } from "node:stream";
import type { AppConfig } from "../../src/config.js";

export interface MockResponse {
  res: ServerResponse;
  statusCode: number;
  headers: Record<string, string | number | string[]>;
  body: string;
  ended: boolean;
}

export function createMockReq(options: {
  method?: string;
  url?: string;
  headers?: Record<string, string>;
  remoteAddress?: string;
  body?: unknown;
  defaultHost?: string;
}): IncomingMessage {
  const payload =
    options.body === undefined
      ? null
      : typeof options.body === "string"
        ? options.body
        : JSON.stringify(options.body);
  const stream = new Readable({
    read() {
      if (payload !== null) {
        this.push(Buffer.from(payload, "utf8"));
      }
      this.push(null);
    },
  }) as unknown as IncomingMessage;
  stream.method = options.method ?? "POST";
  stream.url = options.url ?? "/mcp";
  const lowerHeaders: Record<string, string> = {};
  if (options.defaultHost) {
    lowerHeaders.host = options.defaultHost;
  }
  for (const [k, v] of Object.entries(options.headers ?? {})) {
    lowerHeaders[k.toLowerCase()] = v;
  }
  stream.headers = lowerHeaders;
  stream.rawHeaders = Object.entries(lowerHeaders).flatMap(([k, v]) => [k, v]);
  (stream as { socket: { remoteAddress?: string } }).socket = {
    remoteAddress: options.remoteAddress ?? "127.0.0.1",
  };
  return stream;
}

export function createMockRes(): MockResponse {
  const state: MockResponse = {
    res: undefined as unknown as ServerResponse,
    statusCode: 0,
    headers: {},
    body: "",
    ended: false,
  };
  const emitter = new EventEmitter() as ServerResponse;
  emitter.statusCode = 200;
  let headersSent = false;
  Object.defineProperty(emitter, "headersSent", {
    get: () => headersSent,
  });
  emitter.setHeader = ((name: string, value: string | number | string[]) => {
    state.headers[name.toLowerCase()] = value;
    return emitter;
  }) as ServerResponse["setHeader"];
  emitter.getHeader = ((name: string) => state.headers[name.toLowerCase()]) as ServerResponse["getHeader"];
  emitter.getHeaders = (() => ({ ...state.headers })) as ServerResponse["getHeaders"];
  emitter.removeHeader = ((name: string) => {
    delete state.headers[name.toLowerCase()];
  }) as ServerResponse["removeHeader"];
  emitter.flushHeaders = (() => {
    headersSent = true;
  }) as ServerResponse["flushHeaders"];
  emitter.writeHead = ((
    statusCode: number,
    arg2?: string | Record<string, string | number | string[]>,
    arg3?: Record<string, string | number | string[]>,
  ) => {
    state.statusCode = statusCode;
    emitter.statusCode = statusCode;
    headersSent = true;
    const hdrs = typeof arg2 === "object" ? arg2 : arg3;
    if (hdrs) {
      for (const [k, v] of Object.entries(hdrs)) {
        state.headers[k.toLowerCase()] = v;
      }
    }
    return emitter;
  }) as ServerResponse["writeHead"];
  emitter.write = ((chunk: string | Uint8Array) => {
    headersSent = true;
    state.body += typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
    return true;
  }) as ServerResponse["write"];
  emitter.end = ((chunk?: string | Uint8Array) => {
    headersSent = true;
    if (state.statusCode === 0) {
      state.statusCode = emitter.statusCode;
    }
    if (chunk !== undefined) {
      state.body += typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
    }
    state.ended = true;
    emitter.emit("finish");
    return emitter;
  }) as ServerResponse["end"];
  state.res = emitter;
  return state;
}

export function makeTestConfig(overrides: Partial<AppConfig> = {}): AppConfig {
  return {
    root: ".",
    transport: "http",
    port: 8787,
    panelPort: 8788,
    token: "secret-token-123",
    ingressMode: "google",
    shell: "git-bash",
    defaultTimeoutMs: 45_000,
    maxOutputBytes: 65_536,
    logLevel: "error",
    commandPolicy: { allow: [], deny: [], onUnmatched: "deny" },
    ...overrides,
  };
}
