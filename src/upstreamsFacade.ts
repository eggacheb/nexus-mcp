import type { UpstreamHealthState } from "./circuitBreaker.js";
import type {
  AppConfig,
  ResolvedUpstreamMediaConfig,
  UpstreamConfig,
  UpstreamMediaConfig,
  UpstreamTransport,
} from "./config.js";
import {
  normalizeUpstreamConfig,
  normalizeUpstreamMedia,
  normalizeUpstreams,
  replaceConfigInPlace,
  resolveUpstreamMedia,
  saveConfig,
  validateUpstreamId,
} from "./config.js";
import { errorMessage } from "./httpHelpers.js";
import { logInfo, redactText, sanitizeErrorText } from "./log.js";
import type { AggregatedToolSummary, UpstreamManager, UpstreamStatusSnapshot } from "./upstreamManager.js";

export interface MaskedUpstreamHeader {
  name: string;
  hasValue: boolean;
}

export interface UpstreamSummary {
  id: string;
  url: string;
  enabled: boolean;
  transport: UpstreamTransport;
  headers: MaskedUpstreamHeader[];
  timeoutMs?: number;
  prefix?: string;
  descriptionHint?: string;
  allow?: string[];
  deny?: string[];
  health: UpstreamHealthState;
  lastSyncedAt: number | null;
  toolCount: number;
  lastError: string | null;
}

export interface UpstreamListSnapshot {
  upstreams: UpstreamSummary[];
  upstreamMedia: ResolvedUpstreamMediaConfig;
  tools: AggregatedToolSummary[];
  running: boolean;
}

export interface UpstreamMutationInput {
  id: string;
  url?: string;
  enabled?: boolean;
  transport?: UpstreamTransport;
  headers?: Record<string, string | null>;
  timeoutMs?: number | null;
  prefix?: string | null;
  descriptionHint?: string | null;
  allow?: string[] | null;
  deny?: string[] | null;
}

export type UpstreamUpsertInput = UpstreamMutationInput;

export interface UpstreamMediaLimitsInput {
  maxImageMb?: unknown;
  maxTotalMb?: unknown;
  maxTextKb?: unknown;
}

export interface UpstreamsFacade {
  list(): UpstreamListSnapshot;
  upsert(input: UpstreamMutationInput, mode: "create" | "update"): Promise<UpstreamListSnapshot>;
  remove(id: string): Promise<UpstreamListSnapshot>;
  toggle(id: string, enabled: boolean): Promise<UpstreamListSnapshot>;
  refresh(id?: string): Promise<UpstreamListSnapshot>;
  updateMediaLimits(input: UpstreamMediaLimitsInput): Promise<UpstreamListSnapshot>;
}

export interface UpstreamFacadeError extends Error {
  statusCode: 400 | 404 | 409;
}

export function createUpstreamFacadeError(statusCode: 400 | 404 | 409, message: string): UpstreamFacadeError {
  const err = new Error(sanitizeErrorText(message)) as UpstreamFacadeError;
  err.statusCode = statusCode;
  return err;
}

export function isUpstreamFacadeError(error: unknown): error is UpstreamFacadeError {
  if (!error || typeof error !== "object") return false;
  const code = (error as { statusCode?: unknown }).statusCode;
  return code === 400 || code === 404 || code === 409;
}

/** 面向面板展示的 URL 脱敏：剥离内嵌凭据并将查询串参数值掩码为 ***，避免泄漏 API Key */
export function maskUpstreamUrlForDisplay(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    parsed.username = "";
    parsed.password = "";
    parsed.hash = "";
    const keys = [...parsed.searchParams.keys()];
    if (keys.length === 0) {
      parsed.search = "";
      return parsed.toString();
    }
    const maskedQuery = keys.map((k) => `${encodeURIComponent(k)}=***`).join("&");
    parsed.search = "";
    return `${parsed.toString()}?${maskedQuery}`;
  } catch {
    return rawUrl.split(/[?#]/, 1)[0] ?? rawUrl;
  }
}

export function mergeUpstreamHeadersForMutation(
  id: string,
  mode: "create" | "update",
  existing: Record<string, string> | undefined,
  patch: Record<string, string | null> | undefined,
): Record<string, string> | undefined {
  if (patch === undefined) {
    return existing ? { ...existing } : undefined;
  }
  if (!patch || typeof patch !== "object" || Array.isArray(patch)) {
    throw createUpstreamFacadeError(400, `上游 "${id}" 的 headers 必须是键值对象`);
  }

  // 校验本次提交内部是否存在大小写冲突键
  const seenLower = new Map<string, string>();
  for (const key of Object.keys(patch)) {
    const lower = key.toLowerCase();
    const prev = seenLower.get(lower);
    if (prev !== undefined) {
      throw createUpstreamFacadeError(400, `上游 "${id}" 的 headers 存在大小写冲突键: ${prev} 与 ${key}`);
    }
    seenLower.set(lower, key);
  }

  if (mode === "create") {
    const created: Record<string, string> = {};
    for (const [key, val] of Object.entries(patch)) {
      if (typeof val !== "string" || val === "") {
        throw createUpstreamFacadeError(400, `新建上游 "${id}" 时请求头 "${sanitizeErrorText(key)}" 的值不能为空`);
      }
      created[key] = val;
    }
    return Object.keys(created).length > 0 ? created : undefined;
  }

  // update 语义：省略/空串保持原值（若原键不存在则拒收），非空串覆盖，显式 null 删除该键
  const merged: Record<string, string> = existing ? { ...existing } : {};
  const findExistingKey = (targetLower: string): string | undefined =>
    Object.keys(merged).find((k) => k.toLowerCase() === targetLower);

  for (const [key, val] of Object.entries(patch)) {
    const existingKey = findExistingKey(key.toLowerCase());
    if (val === null) {
      if (existingKey !== undefined) {
        delete merged[existingKey];
      }
      continue;
    }
    if (val === "") {
      if (existingKey === undefined) {
        throw createUpstreamFacadeError(400, `新增请求头 "${sanitizeErrorText(key)}" 的值不能为空`);
      }
      // 原键已存在：保持原值不动
      continue;
    }
    if (typeof val !== "string") {
      throw createUpstreamFacadeError(400, `上游 "${id}" 的请求头 "${sanitizeErrorText(key)}" 值必须是字符串或 null`);
    }
    if (existingKey !== undefined && existingKey !== key) {
      delete merged[existingKey];
    }
    merged[key] = val;
  }

  return Object.keys(merged).length > 0 ? merged : undefined;
}

export interface UpstreamsFacadeDeps {
  config: AppConfig;
  isReady: () => boolean;
  upstreamManager: UpstreamManager;
  withConfigLock: <T>(fn: () => Promise<T>) => Promise<T>;
  applyRuntimeConfigUnlocked: (
    nextConfig: AppConfig,
    options?: { persist?: boolean; onBeforeReconcile?: () => Promise<void> },
  ) => Promise<unknown>;
  getStatuses: () => UpstreamStatusSnapshot[];
  syncMediaLimitsFromConfig: () => void;
}

export function createUpstreamsFacade(deps: UpstreamsFacadeDeps): UpstreamsFacade {
  const {
    config,
    isReady,
    upstreamManager,
    withConfigLock,
    applyRuntimeConfigUnlocked,
    getStatuses,
    syncMediaLimitsFromConfig,
  } = deps;

  function listUpstreamsSnapshot(): UpstreamListSnapshot {
    const ready = isReady();
    const statusById = new Map(getStatuses().map((s) => [s.id, s]));
    const configured = config.upstreams ?? {};
    const list: UpstreamSummary[] = [];

    for (const [id, cfg] of Object.entries(configured)) {
      const status = statusById.get(id);
      const maskedHeaders: MaskedUpstreamHeader[] = cfg.headers
        ? Object.keys(cfg.headers).map((name) => ({ name, hasValue: true }))
        : [];
      list.push({
        id,
        url: maskUpstreamUrlForDisplay(cfg.url),
        enabled: cfg.enabled,
        transport: cfg.transport,
        headers: maskedHeaders,
        ...(cfg.timeoutMs !== undefined ? { timeoutMs: cfg.timeoutMs } : {}),
        ...(cfg.prefix !== undefined ? { prefix: cfg.prefix } : {}),
        ...(cfg.descriptionHint !== undefined ? { descriptionHint: cfg.descriptionHint } : {}),
        ...(cfg.allow !== undefined ? { allow: [...cfg.allow] } : {}),
        ...(cfg.deny !== undefined ? { deny: [...cfg.deny] } : {}),
        health: !ready || !cfg.enabled ? "disconnected" : (status?.health ?? "disconnected"),
        lastSyncedAt: status?.lastSyncedAt ?? null,
        toolCount: !ready || !cfg.enabled ? 0 : (status?.toolCount ?? 0),
        lastError: status?.lastError ? sanitizeErrorText(redactText(status.lastError)) : null,
      });
    }

    return {
      upstreams: list,
      upstreamMedia: resolveUpstreamMedia(config.upstreamMedia),
      tools: ready ? upstreamManager.getAggregatedTools() : [],
      running: ready,
    };
  }

  return {
    list: listUpstreamsSnapshot,

    async upsert(input: UpstreamMutationInput, mode: "create" | "update"): Promise<UpstreamListSnapshot> {
      return withConfigLock(async () => {
        const id = typeof input.id === "string" ? input.id.trim() : "";
        try {
          validateUpstreamId(id);
        } catch (err) {
          throw createUpstreamFacadeError(400, errorMessage(err));
        }

        const currentMap = config.upstreams ?? {};
        const existing = currentMap[id];
        if (mode === "create" && existing) {
          throw createUpstreamFacadeError(409, `上游 MCP "${id}" 已存在`);
        }
        if (mode === "update" && !existing) {
          throw createUpstreamFacadeError(404, `未找到上游 MCP: ${id}`);
        }

        // URL 编辑态契约：省略或等于脱敏展示值时保留原 URL，防止掩码回传破坏查询串
        let nextUrl: unknown;
        if (mode === "create") {
          nextUrl = input.url;
        } else if (input.url === undefined) {
          nextUrl = existing!.url;
        } else if (typeof input.url === "string" && input.url.trim() === maskUpstreamUrlForDisplay(existing!.url)) {
          nextUrl = existing!.url;
        } else {
          nextUrl = input.url;
        }

        const nextHeaders = mergeUpstreamHeadersForMutation(id, mode, existing?.headers, input.headers);

        const rawCandidate: Record<string, unknown> = {
          url: nextUrl,
          enabled: input.enabled !== undefined ? input.enabled : (existing?.enabled ?? true),
          transport: input.transport !== undefined ? input.transport : (existing?.transport ?? "streamable-http"),
        };

        if (nextHeaders !== undefined) {
          rawCandidate.headers = nextHeaders;
        }
        if (input.timeoutMs !== null) {
          const timeoutVal = input.timeoutMs !== undefined ? input.timeoutMs : existing?.timeoutMs;
          if (timeoutVal !== undefined) rawCandidate.timeoutMs = timeoutVal;
        }
        if (input.prefix !== null) {
          const prefixVal = input.prefix !== undefined ? input.prefix : existing?.prefix;
          if (prefixVal !== undefined) rawCandidate.prefix = prefixVal;
        }
        if (input.descriptionHint !== null) {
          const hintVal =
            input.descriptionHint !== undefined ? input.descriptionHint : existing?.descriptionHint;
          if (hintVal !== undefined) rawCandidate.descriptionHint = hintVal;
        }
        if (input.allow !== null) {
          const allowVal = input.allow !== undefined ? input.allow : existing?.allow;
          if (allowVal !== undefined) rawCandidate.allow = allowVal;
        }
        if (input.deny !== null) {
          const denyVal = input.deny !== undefined ? input.deny : existing?.deny;
          if (denyVal !== undefined) rawCandidate.deny = denyVal;
        }

        let validatedSingle: UpstreamConfig;
        let validatedMap: Record<string, UpstreamConfig> | undefined;
        try {
          validatedSingle = normalizeUpstreamConfig(id, rawCandidate);
          validatedMap = normalizeUpstreams({ ...currentMap, [id]: validatedSingle });
        } catch (err) {
          throw createUpstreamFacadeError(400, errorMessage(err));
        }

        const nextConfig: AppConfig = { ...config };
        if (validatedMap && Object.keys(validatedMap).length > 0) {
          nextConfig.upstreams = validatedMap;
        } else {
          delete nextConfig.upstreams;
        }

        await applyRuntimeConfigUnlocked(nextConfig, { persist: true });
        logInfo("panel.upstream_saved", { id, mode, enabled: validatedSingle.enabled, running: isReady() });
        return listUpstreamsSnapshot();
      });
    },

    async remove(id: string): Promise<UpstreamListSnapshot> {
      return withConfigLock(async () => {
        const trimmed = typeof id === "string" ? id.trim() : "";
        const currentMap = config.upstreams ?? {};
        if (!trimmed || !Object.prototype.hasOwnProperty.call(currentMap, trimmed)) {
          throw createUpstreamFacadeError(404, `未找到上游 MCP: ${trimmed || "(空)"}`);
        }

        const rest: Record<string, UpstreamConfig> = {};
        for (const [k, v] of Object.entries(currentMap)) {
          if (k !== trimmed) rest[k] = v;
        }

        const nextConfig: AppConfig = { ...config };
        if (Object.keys(rest).length > 0) {
          nextConfig.upstreams = rest;
        } else {
          delete nextConfig.upstreams;
        }

        await applyRuntimeConfigUnlocked(nextConfig, { persist: true });
        logInfo("panel.upstream_deleted", { id: trimmed, running: isReady() });
        return listUpstreamsSnapshot();
      });
    },

    async toggle(id: string, enabled: boolean): Promise<UpstreamListSnapshot> {
      return withConfigLock(async () => {
        const trimmed = typeof id === "string" ? id.trim() : "";
        const currentMap = config.upstreams ?? {};
        const existing = trimmed ? currentMap[trimmed] : undefined;
        if (!existing) {
          throw createUpstreamFacadeError(404, `未找到上游 MCP: ${trimmed || "(空)"}`);
        }
        if (typeof enabled !== "boolean") {
          throw createUpstreamFacadeError(400, "enabled 必须是布尔值");
        }

        const nextConfig: AppConfig = {
          ...config,
          upstreams: {
            ...currentMap,
            [trimmed]: { ...existing, enabled },
          },
        };

        await applyRuntimeConfigUnlocked(nextConfig, { persist: true });
        logInfo("panel.upstream_toggled", { id: trimmed, enabled, running: isReady() });
        return listUpstreamsSnapshot();
      });
    },

    async refresh(id?: string): Promise<UpstreamListSnapshot> {
      return withConfigLock(async () => {
        if (!isReady()) {
          throw createUpstreamFacadeError(409, "MCP 服务已停止，无法刷新上游工具目录");
        }
        const currentMap = config.upstreams ?? {};
        if (id !== undefined) {
          const trimmed = id.trim();
          const existing = trimmed ? currentMap[trimmed] : undefined;
          if (!existing) {
            throw createUpstreamFacadeError(404, `未找到上游 MCP: ${trimmed || "(空)"}`);
          }
          if (!existing.enabled) {
            throw createUpstreamFacadeError(409, `上游 MCP "${trimmed}" 已禁用，无法刷新工具目录`);
          }
          await upstreamManager.refreshUpstream(trimmed);
          logInfo("panel.upstream_refreshed", { id: trimmed });
          return listUpstreamsSnapshot();
        }

        const enabledIds = Object.entries(currentMap)
          .filter(([, cfg]) => cfg.enabled)
          .map(([uid]) => uid);
        if (enabledIds.length === 0) {
          throw createUpstreamFacadeError(409, "当前没有已启用的上游 MCP 可刷新");
        }
        await Promise.allSettled(enabledIds.map((uid) => upstreamManager.refreshUpstream(uid)));
        logInfo("panel.upstream_refreshed_all", { count: enabledIds.length });
        return listUpstreamsSnapshot();
      });
    },

    async updateMediaLimits(input: UpstreamMediaLimitsInput): Promise<UpstreamListSnapshot> {
      return withConfigLock(async () => {
        let validated: UpstreamMediaConfig;
        try {
          const nextMaxTextKb =
            input.maxTextKb !== undefined ? input.maxTextKb : config.upstreamMedia?.maxTextKb;
          const normalized = normalizeUpstreamMedia(
            {
              maxImageMb: input.maxImageMb,
              maxTotalMb: input.maxTotalMb,
              ...(nextMaxTextKb !== undefined ? { maxTextKb: nextMaxTextKb } : {}),
            },
            "面板 upstreamMedia",
          );
          if (!normalized) {
            throw new Error("请提供合法的 maxImageMb / maxTotalMb");
          }
          validated = normalized;
        } catch (err) {
          throw createUpstreamFacadeError(400, errorMessage(err));
        }

        const nextConfig: AppConfig = {
          ...config,
          upstreamMedia: validated,
        };
        saveConfig(nextConfig);
        replaceConfigInPlace(config, nextConfig);
        syncMediaLimitsFromConfig();
        logInfo("panel.upstream_media_limits", {
          maxImageMb: validated.maxImageMb,
          maxTotalMb: validated.maxTotalMb,
          ...(validated.maxTextKb !== undefined ? { maxTextKb: validated.maxTextKb } : {}),
        });
        return listUpstreamsSnapshot();
      });
    },
  };
}
