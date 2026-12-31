/**
 * 严格校验并推导公网 HTTPS 地址（供 Gemini MCP 接入与跨网节点分发共用）。
 * 严禁将 localhost / 127.* / 0.0.0.0 / [::1] / RFC1918 内网 / *.local / 非 https:// 当作公网地址。
 */

const PRIVATE_IPV4_RE =
  /^(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|127\.\d{1,3}\.\d{1,3}\.\d{1,3}|0\.0\.0\.0|169\.254\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3})$/;

export function isPublicHttpsHostname(hostname: string): boolean {
  const host = hostname.trim().toLowerCase().replace(/^\[|\]$/g, "");
  if (!host) return false;
  if (
    host === "localhost" ||
    host === "::1" ||
    host === "::" ||
    host.endsWith(".localhost") ||
    host.endsWith(".local") ||
    host.endsWith(".internal")
  ) {
    return false;
  }
  if (PRIVATE_IPV4_RE.test(host)) return false;
  if (host.startsWith("fc") || host.startsWith("fd") || host.startsWith("fe80:")) return false;
  return true;
}

export function isPublicHttpsUrl(raw?: string | null): boolean {
  if (!raw) return false;
  try {
    const u = new URL(raw.trim());
    if (u.protocol !== "https:") return false;
    return isPublicHttpsHostname(u.hostname);
  } catch {
    return false;
  }
}

export function normalizeMcpUrl(raw: string, tenantSlug?: string | null): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  if (!trimmed) return "";
  if (trimmed.endsWith("/mcp")) return trimmed;
  if (tenantSlug && !trimmed.includes("/t/")) {
    return `${trimmed}/t/${tenantSlug}/mcp`;
  }
  return `${trimmed}/mcp`;
}

export function getWindowPublicHttpsOrigin(): string {
  if (typeof window === "undefined") return "";
  try {
    const { protocol, hostname, origin } = window.location;
    if (protocol === "https:" && isPublicHttpsHostname(hostname)) {
      return origin.replace(/\/+$/, "");
    }
  } catch {
    // ignore invalid location
  }
  return "";
}

export interface PublicHttpsLookupInput {
  candidates?: Array<string | null | undefined>;
  tenantSlug?: string | null;
}

/**
 * 按优先级从候选地址与当前浏览器公网 https:// origin 中解析出唯一的合法公网 HTTPS MCP 地址。
 * 若均不满足公网 HTTPS 条件，返回空字符串 ""（绝不回退到 http://127.0.0.1 或局域网 IP）。
 */
export function resolvePublicHttpsMcpUrl({
  candidates = [],
  tenantSlug,
}: PublicHttpsLookupInput): string {
  for (const raw of candidates) {
    if (!raw || !raw.trim()) continue;
    if (isPublicHttpsUrl(raw)) {
      return normalizeMcpUrl(raw, tenantSlug);
    }
  }
  const winOrigin = getWindowPublicHttpsOrigin();
  if (winOrigin) {
    return normalizeMcpUrl(winOrigin, tenantSlug);
  }
  return "";
}

/**
 * 解析用于跨网节点下载与配对的公网 HTTPS 基地址（不含 /mcp 尾缀）。
 */
export function resolvePublicHttpsBaseUrl(candidates: Array<string | null | undefined> = []): string {
  for (const raw of candidates) {
    if (!raw || !raw.trim()) continue;
    if (isPublicHttpsUrl(raw)) {
      try {
        const u = new URL(raw.trim());
        const cleanPath = u.pathname.replace(/\/+$/, "").replace(/\/mcp$/, "");
        return `${u.origin}${cleanPath}`;
      } catch {
        continue;
      }
    }
  }
  return getWindowPublicHttpsOrigin();
}
