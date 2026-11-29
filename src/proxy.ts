import { execFileSync } from "node:child_process";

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
