import { execFileSync } from "node:child_process";
import http from "node:http";
import https from "node:https";
import { Readable } from "node:stream";
import type { ReadableStream as WebReadableStream } from "node:stream/web";

export interface ParsedSystemProxy {
  httpProxy?: string;
  httpsProxy?: string;
  noProxy?: string[];
}

function formatProxyUrl(host: string, port: string): string | undefined {
  const portNum = Number(port);
  if (!/^\d+$/.test(port) || !Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
    return undefined;
  }
  const normalizedHost = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  return `http://${normalizedHost}:${portNum}`;
}

/**
 * 解析 macOS `scutil --proxy` 只读输出中的启用状态 HTTP/HTTPS 代理与 ExceptionsList。
 * 格式异常或未启用时返回空对象，绝不抛错。
 */
export function parseScutilProxy(output: string): ParsedSystemProxy {
  const fields = new Map<string, string>();
  const exceptions: string[] = [];
  let inExceptions = false;

  for (const rawLine of output.split(/\r?\n/)) {
    if (inExceptions) {
      if (/^\s*\}\s*$/.test(rawLine)) {
        inExceptions = false;
        continue;
      }
      const itemMatch = rawLine.match(/^\s*\d+\s*:\s*(.+?)\s*$/);
      if (itemMatch && itemMatch[1]) {
        exceptions.push(itemMatch[1]);
      }
      continue;
    }
    if (/^\s*ExceptionsList\s*:\s*<array>/.test(rawLine)) {
      if (!rawLine.includes("}")) {
        inExceptions = true;
      }
      continue;
    }
    const match = rawLine.match(/^\s*([A-Za-z0-9_]+)\s*:\s*(.+?)\s*$/);
    if (match) {
      fields.set(match[1]!, match[2]!);
    }
  }

  const result: ParsedSystemProxy = {};
  if (fields.get("HTTPEnable") === "1") {
    const host = fields.get("HTTPProxy")?.trim();
    const port = fields.get("HTTPPort")?.trim();
    if (host && port) {
      const url = formatProxyUrl(host, port);
      if (url) result.httpProxy = url;
    }
  }
  if (fields.get("HTTPSEnable") === "1") {
    const host = fields.get("HTTPSProxy")?.trim();
    const port = fields.get("HTTPSPort")?.trim();
    if (host && port) {
      const url = formatProxyUrl(host, port);
      if (url) result.httpsProxy = url;
    }
  }
  if (exceptions.length > 0) {
    result.noProxy = exceptions;
  }
  return result;
}

/**
 * 将回环地址与系统 ExceptionsList 去重合并进 NO_PROXY；若原环境存在小写 no_proxy（undici/libcurl 优先级更高），
 * 同步更新 no_proxy 避免遮蔽合并后的回环豁免。
 */
export function mergeNoProxyEnv(env: NodeJS.ProcessEnv, parsedNoProxy: string[] = []): void {
  const existing = [env.NO_PROXY, env.no_proxy]
    .filter((v): v is string => typeof v === "string" && v.trim().length > 0)
    .flatMap((v) => v.split(","))
    .map((s) => s.trim())
    .filter(Boolean);
  const merged = Array.from(new Set([...existing, "127.0.0.1", "localhost", "::1", ...parsedNoProxy])).join(",");
  env.NO_PROXY = merged;
  if (env.no_proxy !== undefined) {
    env.no_proxy = merged;
  }
}

/**
 * macOS 启动期代理回退：若进程未显式设置 HTTP_PROXY / HTTPS_PROXY，
 * 通过 `scutil --proxy` 只读获取系统代理并注入环境，供 Node fetch (`NODE_USE_ENV_PROXY=1`) 与 curl 使用。
 * 同步注入 NO_PROXY（至少包含 127.0.0.1,localhost,::1 与 ExceptionsList）避免回环流量误走代理。
 */
export function applyMacOsSystemProxy(
  env: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
): void {
  if (platform !== "darwin") return;
  const hasHttp = Boolean(env.HTTP_PROXY?.trim() || env.http_proxy?.trim());
  const hasHttps = Boolean(env.HTTPS_PROXY?.trim() || env.https_proxy?.trim());
  if (hasHttp && hasHttps) return;

  try {
    const stdout = execFileSync("scutil", ["--proxy"], {
      encoding: "utf8",
      timeout: 1_500,
      stdio: ["ignore", "pipe", "ignore"],
    });
    const parsed = parseScutilProxy(stdout);
    let injected = false;
    if (!hasHttp && parsed.httpProxy) {
      env.HTTP_PROXY = parsed.httpProxy;
      injected = true;
    }
    if (!hasHttps && (parsed.httpsProxy || parsed.httpProxy)) {
      env.HTTPS_PROXY = parsed.httpsProxy ?? parsed.httpProxy;
      injected = true;
    }
    if (injected) {
      mergeNoProxyEnv(env, parsed.noProxy);
    }
  } catch {
    // 静默降级，不阻断启动
  }
}

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "::1", "[::1]"]);

/** 基于 new URL().hostname 严格判定本机回环地址，防止 localhost.evil.com 伪造 */
export function isLoopbackUrl(input: string | URL): boolean {
  let parsed: URL;
  try {
    parsed = typeof input === "string" ? new URL(input) : input;
  } catch {
    return false;
  }
  return LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase());
}

function makeAbortError(): Error {
  const err = new Error("The operation was aborted");
  err.name = "AbortError";
  return err;
}

async function normalizeRequestBody(
  body: NonNullable<RequestInit["body"]> | null | undefined,
): Promise<Buffer | undefined> {
  if (body === undefined || body === null) return undefined;
  if (typeof body === "string") return Buffer.from(body, "utf8");
  if (Buffer.isBuffer(body)) return body;
  if (body instanceof Uint8Array) return Buffer.from(body.buffer, body.byteOffset, body.byteLength);
  if (body instanceof ArrayBuffer) return Buffer.from(body);
  if (ArrayBuffer.isView(body)) {
    return Buffer.from(body.buffer, body.byteOffset, body.byteLength);
  }
  if (body instanceof URLSearchParams) {
    return Buffer.from(body.toString(), "utf8");
  }
  if (typeof (body as Blob).arrayBuffer === "function") {
    return Buffer.from(await (body as Blob).arrayBuffer());
  }
  if (typeof (body as WebReadableStream<Uint8Array>).getReader === "function") {
    const reader = (body as WebReadableStream<Uint8Array>).getReader();
    const chunks: Buffer[] = [];
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (value) chunks.push(Buffer.from(value));
    }
    return Buffer.concat(chunks);
  }
  return Buffer.from(String(body), "utf8");
}

const NULL_BODY_STATUSES = new Set([101, 204, 205, 304]);

/**
 * 基于 Node 内置 node:http / node:https 的零依赖直连流式 fetch（不走环境代理、禁用 3xx 重定向），
 * 专供本机回环上游 MCP 使用；支持 Readable.toWeb(res) 流式 SSE 与 AbortSignal 立即中止。
 */
export function createDirectFetch(): typeof fetch {
  return async (input: Parameters<typeof fetch>[0], init?: RequestInit): Promise<Response> => {
    const reqObj = input instanceof Request ? input : undefined;
    const rawUrl = reqObj ? reqObj.url : input instanceof URL ? input.href : String(input);
    const parsedUrl = new URL(rawUrl);
    if (parsedUrl.protocol !== "http:" && parsedUrl.protocol !== "https:") {
      throw new Error(`不支持的上游协议: ${parsedUrl.protocol}`);
    }

    const method = (init?.method ?? reqObj?.method ?? "GET").toUpperCase();
    const headers = new Headers(reqObj?.headers);
    if (init?.headers) {
      const override = new Headers(init.headers);
      override.forEach((value, key) => headers.set(key, value));
    }
    const signal = init?.signal ?? reqObj?.signal;
    if (signal?.aborted) {
      throw makeAbortError();
    }

    const bodyBuffer =
      init?.body !== undefined
        ? await normalizeRequestBody(init.body)
        : reqObj && method !== "GET" && method !== "HEAD"
          ? Buffer.from(await reqObj.arrayBuffer())
          : undefined;

    if (bodyBuffer && !headers.has("content-length")) {
      headers.set("content-length", String(bodyBuffer.byteLength));
    }

    const outHeaders: Record<string, string> = {};
    headers.forEach((value, key) => {
      outHeaders[key] = value;
    });

    const transport = parsedUrl.protocol === "https:" ? https : http;

    return await new Promise<Response>((resolve, reject) => {
      let settled = false;
      let activeRes: http.IncomingMessage | null = null;
      const finishReject = (err: Error) => {
        if (settled) return;
        settled = true;
        signal?.removeEventListener("abort", onAbort);
        reject(err);
      };

      const req = transport.request(
        parsedUrl,
        {
          method,
          headers: outHeaders,
        },
        (res) => {
          activeRes = res;
          const status = res.statusCode ?? 500;
          if (status >= 300 && status < 400) {
            res.resume();
            res.destroy();
            finishReject(new Error(`拒绝上游 HTTP 重定向 (${status})`));
            return;
          }

          const resHeaders = new Headers();
          for (const [key, value] of Object.entries(res.headers)) {
            if (value === undefined) continue;
            if (Array.isArray(value)) {
              for (const item of value) resHeaders.append(key, item);
            } else {
              resHeaders.set(key, value);
            }
          }

          if (settled) {
            res.destroy();
            return;
          }
          settled = true;

          const body = NULL_BODY_STATUSES.has(status)
            ? null
            : (Readable.toWeb(res) as unknown as globalThis.ReadableStream<Uint8Array>);
          if (NULL_BODY_STATUSES.has(status)) {
            res.resume();
            signal?.removeEventListener("abort", onAbort);
          } else {
            res.once("end", () => signal?.removeEventListener("abort", onAbort));
            res.once("close", () => signal?.removeEventListener("abort", onAbort));
          }

          resolve(
            new Response(body, {
              status,
              statusText: res.statusMessage ?? "",
              headers: resHeaders,
            }),
          );
        },
      );

      const onAbort = () => {
        const abortErr = makeAbortError();
        req.destroy(abortErr);
        activeRes?.destroy(abortErr);
        finishReject(abortErr);
      };

      if (signal) {
        if (signal.aborted) {
          onAbort();
          return;
        }
        signal.addEventListener("abort", onAbort, { once: true });
      }

      req.once("error", (err) => {
        finishReject(err instanceof Error ? err : new Error(String(err)));
      });

      if (bodyBuffer) {
        req.write(bodyBuffer);
      }
      req.end();
    });
  };
}

/**
 * 供非回环远程 https:// 上游使用：基于全局 fetch 固定禁用 HTTP 3xx 自动重定向，
 * 防止重定向绕过白名单或跨源泄露静态请求头。
 */
export function createNoRedirectFetch(baseFetch: typeof fetch = globalThis.fetch): typeof fetch {
  return async (input: Parameters<typeof fetch>[0], init?: RequestInit): Promise<Response> => {
    const response = await baseFetch(input, { ...init, redirect: "error" });
    if (response.status >= 300 && response.status < 400) {
      await response.body?.cancel().catch(() => undefined);
      throw new Error(`拒绝上游 HTTP 重定向 (${response.status})`);
    }
    return response;
  };
}
