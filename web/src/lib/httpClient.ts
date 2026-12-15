export async function parseResp<T>(res: Response): Promise<T> {
  const text = await res.text();
  let data: unknown = null;
  let parsedOk = false;
  if (text) {
    try {
      data = JSON.parse(text);
      parsedOk = true;
    } catch {
      data = { error: text };
    }
  } else if (res.status === 204) {
    data = {};
    parsedOk = true;
  }

  if (!res.ok) {
    const errMsg =
      typeof data === "object" &&
      data !== null &&
      "error" in data &&
      typeof (data as { error?: unknown }).error === "string"
        ? (data as { error: string }).error
        : `请求失败 (HTTP ${res.status})`;
    throw new Error(errMsg);
  }

  if (!parsedOk || typeof data !== "object" || data === null || Array.isArray(data)) {
    throw new Error(`服务返回了非预期的响应格式 (HTTP ${res.status})`);
  }

  return data as T;
}

export async function apiGet<T>(url: string): Promise<T> {
  const res = await fetch(url, { cache: "no-store" });
  return parseResp<T>(res);
}

export async function apiPost<T>(url: string, body: unknown = {}): Promise<T> {
  const res = await fetch(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  return parseResp<T>(res);
}

export async function apiPut<T>(url: string, body: unknown = {}): Promise<T> {
  const res = await fetch(url, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  return parseResp<T>(res);
}

export async function apiDelete<T>(url: string): Promise<T> {
  const res = await fetch(url, { method: "DELETE" });
  return parseResp<T>(res);
}
