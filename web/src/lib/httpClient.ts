import { invokePanelApi, isTauriDesktop } from "./tauriDesktop";
import { HttpStatusError, parseStatusAndTextCore } from "./httpErrors.mjs";

export { HttpStatusError };

export function parseStatusAndText<T>(status: number, ok: boolean, text: string): T {
  return parseStatusAndTextCore<T>(status, ok, text);
}

export async function parseResp<T>(res: Response): Promise<T> {
  const text = await res.text();
  return parseStatusAndText<T>(res.status, res.ok, text);
}

async function requestJson<T>(
  method: "GET" | "POST" | "PUT" | "DELETE",
  url: string,
  body?: unknown
): Promise<T> {
  if (isTauriDesktop() && url.startsWith("/api/")) {
    const serialized = body !== undefined ? JSON.stringify(body) : undefined;
    let proxied;
    try {
      proxied = await invokePanelApi(method, url, serialized);
    } catch (err) {
      throw err instanceof Error ? err : new Error(String(err));
    }
    return parseStatusAndText<T>(
      proxied.status,
      proxied.status >= 200 && proxied.status < 300,
      proxied.body
    );
  }

  if (method === "GET") {
    const res = await fetch(url, { cache: "no-store" });
    return parseResp<T>(res);
  }
  if (method === "POST") {
    const res = await fetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    return parseResp<T>(res);
  }
  if (method === "PUT") {
    const res = await fetch(url, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    return parseResp<T>(res);
  }
  const res = await fetch(url, { method: "DELETE" });
  return parseResp<T>(res);
}

export async function apiGet<T>(url: string): Promise<T> {
  return requestJson<T>("GET", url);
}

export async function apiPost<T>(url: string, body: unknown = {}): Promise<T> {
  return requestJson<T>("POST", url, body);
}

export async function apiPut<T>(url: string, body: unknown = {}): Promise<T> {
  return requestJson<T>("PUT", url, body);
}

export async function apiDelete<T>(url: string): Promise<T> {
  return requestJson<T>("DELETE", url);
}
