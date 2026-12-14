export type WebSessionProvider = "gemini" | "chatgpt" | "claude" | "custom";

export interface SessionWebMeta {
  webProvider?: WebSessionProvider;
  webChatId?: string;
  webUrl?: string;
  webTitle?: string;
}

export interface WebSessionInput {
  webUrl?: string | null;
  webChatId?: string | null;
  webProvider?: string | null;
  webTitle?: string | null;
}

export const MAX_WEB_URL_LENGTH = 512;
const MAX_WEB_CHAT_ID_LENGTH = 160;
const MAX_WEB_TITLE_LENGTH = 200;

const VALID_PROVIDERS: ReadonlySet<string> = new Set([
  "gemini",
  "chatgpt",
  "claude",
  "custom",
]);

export function isWebSessionProvider(value: unknown): value is WebSessionProvider {
  return typeof value === "string" && VALID_PROVIDERS.has(value);
}

/**
 * 过滤掉所有 undefined / null / 空串字段，确保返回对象仅包含非空字符串属性，
 * 严防序列化或对象比对时出现 `key: undefined` / `key: null`。
 */
export function compactWebMeta(meta?: SessionWebMeta | null): SessionWebMeta {
  if (!meta) return {};
  const out: SessionWebMeta = {};
  if (isWebSessionProvider(meta.webProvider)) {
    out.webProvider = meta.webProvider;
  }
  if (typeof meta.webChatId === "string" && meta.webChatId.trim() !== "") {
    out.webChatId = meta.webChatId.trim();
  }
  if (typeof meta.webUrl === "string" && meta.webUrl.trim() !== "") {
    out.webUrl = meta.webUrl.trim();
  }
  if (typeof meta.webTitle === "string" && meta.webTitle.trim() !== "") {
    out.webTitle = meta.webTitle.trim();
  }
  return out;
}

export function hasAnyWebMeta(meta?: SessionWebMeta | null): boolean {
  const compacted = compactWebMeta(meta);
  return (
    compacted.webProvider !== undefined ||
    compacted.webChatId !== undefined ||
    compacted.webUrl !== undefined ||
    compacted.webTitle !== undefined
  );
}

/** 原地同步网页会话元数据属性到目标对象：非空则赋值，未设置则 delete 对应键 */
export function applyWebMetaInPlace(target: SessionWebMeta, meta?: SessionWebMeta | null): void {
  const compacted = compactWebMeta(meta);
  if (compacted.webProvider !== undefined) {
    target.webProvider = compacted.webProvider;
  } else {
    delete target.webProvider;
  }
  if (compacted.webChatId !== undefined) {
    target.webChatId = compacted.webChatId;
  } else {
    delete target.webChatId;
  }
  if (compacted.webUrl !== undefined) {
    target.webUrl = compacted.webUrl;
  } else {
    delete target.webUrl;
  }
  if (compacted.webTitle !== undefined) {
    target.webTitle = compacted.webTitle;
  } else {
    delete target.webTitle;
  }
}

function normalizeProviderInput(raw: string | null | undefined): WebSessionProvider | undefined {
  if (raw === undefined || raw === null) return undefined;
  const trimmed = raw.trim().toLowerCase();
  if (!trimmed) return undefined;
  if (isWebSessionProvider(trimmed)) {
    return trimmed;
  }
  throw new Error(
    `不支持的 webProvider "${raw}"，仅允许 gemini、chatgpt、claude 或 custom`,
  );
}

function normalizeChatIdInput(raw: string | null | undefined): string | undefined {
  if (raw === undefined || raw === null) return undefined;
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  if (trimmed.length > MAX_WEB_CHAT_ID_LENGTH) {
    throw new Error(`网页对话 ID 长度不能超过 ${MAX_WEB_CHAT_ID_LENGTH} 个字符`);
  }
  if (/[\s/?#\\]/.test(trimmed)) {
    throw new Error("网页对话 ID 不能包含空白字符、斜杠或 URL 分隔符");
  }
  return trimmed;
}

function normalizeTitleInput(raw: string | null | undefined): string | undefined {
  if (raw === undefined || raw === null) return undefined;
  const cleaned = raw.replace(/[\r\n\t]+/g, " ").trim();
  if (!cleaned) return undefined;
  return cleaned.length > MAX_WEB_TITLE_LENGTH
    ? cleaned.slice(0, MAX_WEB_TITLE_LENGTH)
    : cleaned;
}

function safeDecodeSegment(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
}

function validateAndDetectUrl(rawUrl: string): {
  webUrl: string;
  detectedProvider: WebSessionProvider;
  detectedChatId?: string;
} {
  if (rawUrl.length > MAX_WEB_URL_LENGTH) {
    throw new Error(`网页链接长度不能超过 ${MAX_WEB_URL_LENGTH} 个字符`);
  }
  if (/\s/.test(rawUrl)) {
    throw new Error("网页链接不能包含空白字符");
  }

  const schemeMatch = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(rawUrl);
  if (schemeMatch) {
    const scheme = schemeMatch[1]!.toLowerCase();
    if (scheme !== "http" && scheme !== "https") {
      throw new Error(`不支持的网页链接协议 "${scheme}:"，仅允许 http:// 或 https://`);
    }
  }

  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    throw new Error("网页链接格式无效，必须是以 http:// 或 https:// 开头的完整 URL");
  }

  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Error(
      `不支持的网页链接协议 "${parsed.protocol}"，仅允许 http:// 或 https://`,
    );
  }
  if (parsed.username || parsed.password) {
    throw new Error("网页链接不允许包含内嵌用户名或密码凭据");
  }
  if (!parsed.hostname) {
    throw new Error("网页链接缺少有效的主机名");
  }

  const host = parsed.hostname.toLowerCase();
  const segments = parsed.pathname.split("/").filter(Boolean);

  if (host === "gemini.google.com") {
    const appIdx = segments.indexOf("app");
    if (appIdx !== -1 && segments[appIdx + 1]) {
      return {
        webUrl: rawUrl,
        detectedProvider: "gemini",
        detectedChatId: safeDecodeSegment(segments[appIdx + 1]!),
      };
    }
    const gemIdx = segments.indexOf("gem");
    if (gemIdx !== -1 && segments[gemIdx + 1] && segments[gemIdx + 2]) {
      return {
        webUrl: rawUrl,
        detectedProvider: "gemini",
        detectedChatId: safeDecodeSegment(segments[gemIdx + 2]!),
      };
    }
    return {
      webUrl: rawUrl,
      detectedProvider: "gemini",
    };
  }

  if (host === "chatgpt.com" || host === "www.chatgpt.com" || host === "chat.openai.com") {
    const cIdx = segments.indexOf("c");
    if (cIdx !== -1 && segments[cIdx + 1]) {
      return {
        webUrl: rawUrl,
        detectedProvider: "chatgpt",
        detectedChatId: safeDecodeSegment(segments[cIdx + 1]!),
      };
    }
    return {
      webUrl: rawUrl,
      detectedProvider: "chatgpt",
    };
  }

  if (host === "claude.ai" || host === "www.claude.ai") {
    const chatIdx = segments.indexOf("chat");
    if (chatIdx !== -1 && segments[chatIdx + 1]) {
      return {
        webUrl: rawUrl,
        detectedProvider: "claude",
        detectedChatId: safeDecodeSegment(segments[chatIdx + 1]!),
      };
    }
    return {
      webUrl: rawUrl,
      detectedProvider: "claude",
    };
  }

  return {
    webUrl: rawUrl,
    detectedProvider: "custom",
  };
}

function looksLikeGeminiChatId(id: string): boolean {
  return /^c_[0-9a-f]+$/i.test(id) || /^[0-9a-f]{16}$/i.test(id);
}

function synthesizeUrlFromChatId(
  id: string,
  provider: WebSessionProvider | undefined,
): { webProvider?: WebSessionProvider; webUrl?: string } {
  const effectiveProvider =
    provider ?? (looksLikeGeminiChatId(id) ? "gemini" : undefined);

  if (effectiveProvider === "gemini") {
    const stripped = id.replace(/^c_/, "");
    return {
      webProvider: "gemini",
      webUrl: `https://gemini.google.com/app/${encodeURIComponent(stripped)}`,
    };
  }
  if (effectiveProvider === "chatgpt") {
    return {
      webProvider: "chatgpt",
      webUrl: `https://chatgpt.com/c/${encodeURIComponent(id)}`,
    };
  }
  if (effectiveProvider === "claude") {
    return {
      webProvider: "claude",
      webUrl: `https://claude.ai/chat/${encodeURIComponent(id)}`,
    };
  }
  return {
    ...(effectiveProvider ? { webProvider: effectiveProvider } : {}),
  };
}

/**
 * 校验并规范化网页会话元数据输入：
 * - 严格拦截非 http(s) 协议、内嵌账密与超长链接；
 * - 从 Gemini / ChatGPT / Claude 对话链接自动提取 webProvider 与 webChatId（保留原 webUrl 多账号路径）；
 * - 仅传 webChatId 时按 webProvider（或 Gemini c_<hex> / 16 位 hex 特征）自动合成直达 webUrl。
 */
export function parseWebSessionInput(input: WebSessionInput): SessionWebMeta {
  const explicitProvider = normalizeProviderInput(input.webProvider);
  const explicitChatId = normalizeChatIdInput(input.webChatId);
  const webTitle = normalizeTitleInput(input.webTitle);
  const rawUrl = typeof input.webUrl === "string" ? input.webUrl.trim() : "";

  if (rawUrl) {
    const { webUrl, detectedProvider, detectedChatId } = validateAndDetectUrl(rawUrl);
    return compactWebMeta({
      webProvider: explicitProvider ?? detectedProvider,
      webChatId: explicitChatId ?? detectedChatId,
      webUrl,
      webTitle,
    });
  }

  if (explicitChatId) {
    const synthesized = synthesizeUrlFromChatId(explicitChatId, explicitProvider);
    if (synthesized.webUrl && synthesized.webUrl.length > MAX_WEB_URL_LENGTH) {
      throw new Error(`合成的网页链接长度超过 ${MAX_WEB_URL_LENGTH} 个字符`);
    }
    return compactWebMeta({
      webProvider: synthesized.webProvider,
      webChatId: explicitChatId,
      webUrl: synthesized.webUrl,
      webTitle,
    });
  }

  return compactWebMeta({
    webProvider: explicitProvider,
    webTitle,
  });
}

/**
 * 将增量 patch 合并到会话既有网页元数据上：
 * - `patch === null` 清空全部 4 个网页元数据字段；
 * - 未传入（`=== undefined`）的字段保留原值，传入 `null` 或空串的字段清除对应属性；
 * - 更新 `webUrl` 或 `webChatId` 时自动重算派生的直达链接与平台标识。
 */
export function mergeWebSessionMeta(
  existing: SessionWebMeta | undefined,
  patch: WebSessionInput | null,
): SessionWebMeta {
  if (patch === null) return {};

  const prev = compactWebMeta(existing);
  const hasUrlKey = patch.webUrl !== undefined;
  const hasChatIdKey = patch.webChatId !== undefined;
  const hasProviderKey = patch.webProvider !== undefined;
  const hasTitleKey = patch.webTitle !== undefined;

  const nextTitle = hasTitleKey ? normalizeTitleInput(patch.webTitle) : prev.webTitle;

  if (hasUrlKey) {
    const trimmedUrl = typeof patch.webUrl === "string" ? patch.webUrl.trim() : "";
    if (trimmedUrl) {
      const parsed = parseWebSessionInput({
        webUrl: trimmedUrl,
        webChatId: hasChatIdKey ? patch.webChatId : undefined,
        webProvider: hasProviderKey ? patch.webProvider : undefined,
        webTitle: nextTitle,
      });
      return compactWebMeta(parsed);
    }
    // 显式传空串或 null 清空 webUrl：若同时传了新的非空 webChatId 则按新 webChatId 合成，否则一并清除旧 URL 关联
    const nextChatId = hasChatIdKey ? normalizeChatIdInput(patch.webChatId) : undefined;
    const nextProvider = hasProviderKey ? normalizeProviderInput(patch.webProvider) : undefined;
    if (nextChatId) {
      return parseWebSessionInput({
        webChatId: nextChatId,
        webProvider: nextProvider,
        webTitle: nextTitle,
      });
    }
    return compactWebMeta({
      webProvider: nextProvider,
      webTitle: nextTitle,
    });
  }

  if (hasChatIdKey) {
    const trimmedId = typeof patch.webChatId === "string" ? patch.webChatId.trim() : "";
    if (trimmedId) {
      const explicitProv = hasProviderKey
        ? normalizeProviderInput(patch.webProvider)
        : looksLikeGeminiChatId(trimmedId)
          ? undefined
          : prev.webProvider;
      return parseWebSessionInput({
        webChatId: trimmedId,
        webProvider: explicitProv,
        webTitle: nextTitle,
      });
    }
    // 显式清空 webChatId，保留未清空的其余字段
    const nextProvider = hasProviderKey
      ? normalizeProviderInput(patch.webProvider)
      : prev.webProvider;
    return compactWebMeta({
      webProvider: nextProvider,
      webUrl: prev.webUrl,
      webTitle: nextTitle,
    });
  }

  // 未改动 webUrl 与 webChatId（例如仅更新 webTitle 或 webProvider）
  const nextProvider = hasProviderKey
    ? normalizeProviderInput(patch.webProvider)
    : prev.webProvider;

  // 若此前仅有 webChatId 无 webUrl，且此次补上了 webProvider，则自动补齐合成链接
  if (!prev.webUrl && prev.webChatId && nextProvider) {
    return parseWebSessionInput({
      webChatId: prev.webChatId,
      webProvider: nextProvider,
      webTitle: nextTitle,
    });
  }

  return compactWebMeta({
    webProvider: nextProvider,
    webChatId: prev.webChatId,
    webUrl: prev.webUrl,
    webTitle: nextTitle,
  });
}

/** 从磁盘持久化 JSON 对象安全恢复 SessionWebMeta，损坏字段静默丢弃不阻断会话恢复 */
export function loadSanitizedWebMetaFromDisk(obj: Record<string, unknown>): SessionWebMeta {
  let webUrl: string | undefined;
  let detectedProvider: WebSessionProvider | undefined;
  let detectedChatId: string | undefined;
  if (typeof obj.webUrl === "string" && obj.webUrl.trim()) {
    try {
      const res = validateAndDetectUrl(obj.webUrl.trim());
      webUrl = res.webUrl;
      detectedProvider = res.detectedProvider;
      detectedChatId = res.detectedChatId;
    } catch {
      // 忽略损坏的持久化 URL
    }
  }

  let webProvider: WebSessionProvider | undefined;
  if (isWebSessionProvider(obj.webProvider)) {
    webProvider = obj.webProvider;
  } else if (detectedProvider) {
    webProvider = detectedProvider;
  }

  let webChatId: string | undefined;
  if (typeof obj.webChatId === "string" && obj.webChatId.trim()) {
    try {
      webChatId = normalizeChatIdInput(obj.webChatId);
    } catch {
      // ignore
    }
  } else if (detectedChatId) {
    webChatId = detectedChatId;
  }

  let webTitle: string | undefined;
  if (typeof obj.webTitle === "string" && obj.webTitle.trim()) {
    webTitle = normalizeTitleInput(obj.webTitle);
  }

  return compactWebMeta({
    webProvider,
    webChatId,
    webUrl,
    webTitle,
  });
}
