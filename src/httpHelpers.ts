import type { IncomingMessage, ServerResponse } from "node:http";
import { summarizeText } from "./log.js";

/** 跨 realm 安全提取错误消息，避免直接强制断言 (error as Error).message */
export function errorMessage(error: unknown): string {
  return String((error as { message?: unknown })?.message ?? error);
}

/** 路径、请求头或可控文本字段脱敏并截断，严禁残留 "authorization" 字样 */
export function redactLogField(text: string, secret: string, maxLen = 120): string {
  const safe = text.replace(/authorization/gi, "auth");
  return summarizeText(safe, maxLen, secret);
}

/** 8787 端口所有 JSON / HTML / 404 响应统一附带的安全响应头 */
export const SECURITY_HEADERS: Readonly<Record<string, string>> = {
  "X-Content-Type-Options": "nosniff",
  "Cache-Control": "no-store",
  "Referrer-Policy": "no-referrer",
  "X-Robots-Tag": "noindex, nofollow",
};

const PROXY_FORWARDING_HEADERS = [
  "cf-connecting-ip",
  "cf-ray",
  "x-forwarded-for",
  "x-real-ip",
  "forwarded",
] as const;

export function headerString(req: IncomingMessage, name: string): string | undefined {
  const raw = req.headers[name];
  const text = Array.isArray(raw) ? raw[0] : raw;
  const trimmed = typeof text === "string" ? text.trim() : "";
  return trimmed || undefined;
}

export function isLoopbackAddress(address: string | undefined): boolean {
  if (!address) return false;
  if (address === "::1") return true;
  return address === "127.0.0.1" || address.startsWith("127.") || address.startsWith("::ffff:127.");
}

/** 识别经 cloudflared 隧道或反向代理转发进本机回环端口的请求 */
export function hasProxyForwardingHeaders(req: IncomingMessage): boolean {
  for (const name of PROXY_FORWARDING_HEADERS) {
    const raw = req.headers[name];
    const text = Array.isArray(raw) ? raw.join(",") : raw;
    if (typeof text === "string" && text.trim() !== "") {
      return true;
    }
  }
  return false;
}

/** 公网流量判定：非 loopback 直连，或 loopback 但携带代理转发头 */
export function isPublicRequest(req: IncomingMessage): boolean {
  return !isLoopbackAddress(req.socket.remoteAddress) || hasProxyForwardingHeaders(req);
}

/**
 * 统一来源 IP 提取：仅在 socket 为 loopback（经本机 cloudflared 转发）时采信 CF-Connecting-IP；
 * 非 loopback 直连直接取 socket.remoteAddress，防止伪造头绕过校验或限速。
 */
export function extractClientIp(req: IncomingMessage): string | undefined {
  const remote = req.socket.remoteAddress;
  if (isLoopbackAddress(remote)) {
    const cfIp = headerString(req, "cf-connecting-ip");
    if (cfIp) return cfIp.split(",")[0]?.trim() || remote;
  }
  return remote;
}

export function sendJson(
  res: ServerResponse,
  status: number,
  payload: unknown,
  headers: Record<string, string> = {},
): void {
  const body = JSON.stringify(payload);
  res.writeHead(status, {
    ...SECURITY_HEADERS,
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(body),
    ...headers,
  });
  res.end(body);
}

export function sendHtml(
  res: ServerResponse,
  status: number,
  html: string,
  headers: Record<string, string> = {},
): void {
  res.writeHead(status, {
    ...SECURITY_HEADERS,
    "Content-Type": "text/html; charset=utf-8",
    ...headers,
  });
  res.end(html);
}

/** 为无协议前缀的隧道域名补全 https:// */
export function ensureHttpUrl(raw: string): string {
  return /^https?:\/\//i.test(raw) ? raw : `https://${raw}`;
}

/** 公网全路径与未匹配路由统一的极简隐身 404，不泄露任何端点线索 */
export function sendStealthNotFound(res: ServerResponse): void {
  sendJson(res, 404, { error: "Not Found" });
}

export function sendRpcError(
  res: ServerResponse,
  status: number,
  code: number,
  message: string,
  headers: Record<string, string> = {},
): void {
  sendJson(res, status, { jsonrpc: "2.0", error: { code, message }, id: null }, headers);
}

/**
 * 读完整请求体。超过 maxBytes 不直接断开连接：
 * 把流排干，让调用方还能把 413 送回客户端。
 */
export function readBody(req: IncomingMessage, maxBytes: number): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let size = 0;
    let tooLarge = false;
    req.on("data", (chunk: Buffer) => {
      size += chunk.length;
      if (size > maxBytes) {
        tooLarge = true;
        chunks.length = 0;
        return;
      }
      chunks.push(chunk);
    });
    req.on("end", () => {
      if (tooLarge) {
        const err = new Error(`请求体超过 ${maxBytes} 字节`) as Error & { payloadTooLarge?: true };
        err.payloadTooLarge = true;
        reject(err);
        return;
      }
      resolve(Buffer.concat(chunks).toString("utf8"));
    });
    req.on("error", reject);
  });
}
