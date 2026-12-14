import { statSync, type Stats } from "node:fs";
import path from "node:path";
import type { AppConfig, TargetConfig } from "./config.js";
import {
  normalizeTargetConfig,
  normalizeTargets,
  replaceConfigInPlace,
  validateTargetId,
} from "./config.js";
import { errorMessage } from "./httpHelpers.js";
import { logInfo, sanitizeErrorText } from "./log.js";

export interface TargetUpsertInput {
  id: string;
  nodeId?: string;
  path: string;
  label?: string | null;
}

export interface TargetsFacade {
  list(): TargetConfig[];
  get(id: string): TargetConfig | undefined;
  upsert(input: TargetUpsertInput): Promise<TargetConfig>;
  remove(id: string): Promise<boolean>;
}

export interface TargetFacadeError extends Error {
  statusCode: 400 | 404 | 409;
}

export function createTargetFacadeError(statusCode: 400 | 404 | 409, message: string): TargetFacadeError {
  const err = new Error(sanitizeErrorText(message)) as TargetFacadeError;
  err.statusCode = statusCode;
  return err;
}

export function isTargetFacadeError(error: unknown): error is TargetFacadeError {
  if (!error || typeof error !== "object") return false;
  const code = (error as { statusCode?: unknown }).statusCode;
  return code === 400 || code === 404 || code === 409;
}

/** 默认本地目录校验：确保路径存在且是目录，返回规范化绝对路径 */
export function defaultValidateLocalDir(dirPath: string): string {
  const resolved = path.resolve(dirPath);
  let stats: Stats;
  try {
    stats = statSync(resolved);
  } catch {
    throw createTargetFacadeError(400, `本地目标目录不存在或无法访问: ${resolved}`);
  }
  if (!stats.isDirectory()) {
    throw createTargetFacadeError(400, `本地目标路径不是目录: ${resolved}`);
  }
  return resolved;
}

export interface TargetsFacadeDeps {
  getConfig: () => AppConfig;
  withConfigLock: <T>(fn: () => Promise<T>) => Promise<T>;
  saveConfig: (config: AppConfig) => void;
  validateLocalDir: (dirPath: string) => string | void | Promise<string | void>;
}

export function createTargetsFacade(deps: TargetsFacadeDeps): TargetsFacade {
  const { getConfig, withConfigLock, saveConfig, validateLocalDir } = deps;

  return {
    list(): TargetConfig[] {
      const configured = getConfig().targets ?? {};
      return Object.values(configured).map((item) => ({ ...item }));
    },

    get(id: string): TargetConfig | undefined {
      const trimmed = typeof id === "string" ? id.trim() : "";
      if (!trimmed) return undefined;
      const configured = getConfig().targets;
      if (!configured || !Object.prototype.hasOwnProperty.call(configured, trimmed)) {
        return undefined;
      }
      const found = configured[trimmed];
      return found ? { ...found } : undefined;
    },

    async upsert(input: TargetUpsertInput): Promise<TargetConfig> {
      return withConfigLock(async () => {
        const id = typeof input?.id === "string" ? input.id.trim() : "";
        try {
          validateTargetId(id);
        } catch (err) {
          throw createTargetFacadeError(400, errorMessage(err));
        }

        const config = getConfig();
        const currentMap = config.targets ?? {};
        const existing = Object.prototype.hasOwnProperty.call(currentMap, id) ? currentMap[id] : undefined;

        const rawCandidate: Record<string, unknown> = {
          id,
          nodeId: input.nodeId !== undefined ? input.nodeId : (existing?.nodeId ?? "local"),
          path: input.path,
        };
        if (input.label !== null) {
          const labelVal = input.label !== undefined ? input.label : existing?.label;
          if (labelVal !== undefined) rawCandidate.label = labelVal;
        }

        let validated: TargetConfig;
        try {
          validated = normalizeTargetConfig(id, rawCandidate);
        } catch (err) {
          throw createTargetFacadeError(400, errorMessage(err));
        }

        if (validated.nodeId === "local") {
          try {
            const checked = await validateLocalDir(validated.path);
            if (typeof checked === "string" && checked.trim()) {
              validated = { ...validated, path: checked.trim() };
            }
          } catch (err) {
            if (isTargetFacadeError(err)) throw err;
            throw createTargetFacadeError(400, errorMessage(err));
          }
        }

        let validatedMap: Record<string, TargetConfig> | undefined;
        try {
          validatedMap = normalizeTargets({ ...currentMap, [id]: validated });
        } catch (err) {
          throw createTargetFacadeError(400, errorMessage(err));
        }

        const nextConfig: AppConfig = { ...config };
        if (validatedMap && Object.keys(validatedMap).length > 0) {
          nextConfig.targets = validatedMap;
        } else {
          delete nextConfig.targets;
        }

        saveConfig(nextConfig);
        replaceConfigInPlace(config, nextConfig);
        logInfo("targets.upserted", { id, nodeId: validated.nodeId, updated: Boolean(existing) });
        return { ...validated };
      });
    },

    async remove(id: string): Promise<boolean> {
      return withConfigLock(async () => {
        const trimmed = typeof id === "string" ? id.trim() : "";
        const config = getConfig();
        const currentMap = config.targets ?? {};
        if (!trimmed || !Object.prototype.hasOwnProperty.call(currentMap, trimmed)) {
          return false;
        }

        const rest: Record<string, TargetConfig> = {};
        for (const [key, value] of Object.entries(currentMap)) {
          if (key !== trimmed) rest[key] = value;
        }

        const nextConfig: AppConfig = { ...config };
        if (Object.keys(rest).length > 0) {
          nextConfig.targets = rest;
        } else {
          delete nextConfig.targets;
        }

        saveConfig(nextConfig);
        replaceConfigInPlace(config, nextConfig);
        logInfo("targets.removed", { id: trimmed });
        return true;
      });
    },
  };
}
