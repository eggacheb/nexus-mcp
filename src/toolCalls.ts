import { truncateMiddleUtf8 } from "./errorFormat.js";
import { redactText, sanitizeErrorText } from "./log.js";

/** 进程内工具调用环形缓冲最大保留条数 */
export const MAX_TOOL_CALL_RECORDS = 300;

/** 单条工具调用 args 与 resultPreview 的 UTF-8 字节上限（4 KB） */
export const MAX_PREVIEW_BYTES = 4_096;

/** 默认查询返回条数 */
export const DEFAULT_TOOL_CALL_LIMIT = 100;

export type ToolCallSource = "builtin" | "upstream";
export type ToolCallStatus = "running" | "ok" | "error";

export interface ToolCallRecord {
  id: string;
  sessionId: string;
  sid: string;
  tool: string;
  source: ToolCallSource;
  upstreamId?: string;
  targetId?: string;
  status: ToolCallStatus;
  startedAt: number;
  endedAt?: number;
  durationMs?: number;
  args: string;
  argsTruncated?: boolean;
  resultPreview?: string;
  resultTruncated?: boolean;
  isError?: boolean;
}

export interface ToolCallStartInput {
  sessionId?: string;
  tool: string;
  source: ToolCallSource;
  upstreamId?: string;
  targetId?: string;
  arguments?: unknown;
  startedAt?: number;
}

export interface ToolCallFinishInput {
  result?: {
    content?: unknown;
    isError?: boolean;
  };
  error?: unknown;
  resultPreview?: string;
  isError?: boolean;
  upstreamId?: string;
  targetId?: string;
  endedAt?: number;
}

export interface ToolCallQueryOptions {
  sid?: string;
  sids?: string[];
  status?: ToolCallStatus;
  q?: string;
  limit?: number;
}

export interface ToolCallStoreOptions {
  maxRecords?: number;
  maxPreviewBytes?: number;
  now?: () => number;
}

export function parseToolCallStatus(raw: string): ToolCallStatus | null {
  const normalized = raw.trim().toLowerCase();
  if (normalized === "running" || normalized === "ok" || normalized === "error") {
    return normalized;
  }
  return null;
}

function sanitizeAndCap(
  raw: string,
  maxBytes: number,
): { text: string; truncated: boolean } {
  const sanitized = sanitizeErrorText(redactText(raw));
  if (Buffer.byteLength(sanitized, "utf8") <= maxBytes) {
    return { text: sanitized, truncated: false };
  }
  return {
    text: sanitizeErrorText(redactText(truncateMiddleUtf8(sanitized, maxBytes))),
    truncated: true,
  };
}

function formatArgsJson(rawArgs: unknown): string {
  if (rawArgs === undefined) return "{}";
  if (typeof rawArgs === "string") return rawArgs;
  try {
    const formatted = JSON.stringify(rawArgs, null, 2);
    return typeof formatted === "string" ? formatted : String(rawArgs);
  } catch {
    return String(rawArgs);
  }
}

/** 提取 MCP CallToolResult.content 的可读预览：拼接 text 块，非 text 块生成简短占位（如 [image/png]） */
export function extractResultContentPreview(content: unknown): string {
  if (!Array.isArray(content)) return "";
  const parts: string[] = [];
  for (const block of content) {
    if (!block || typeof block !== "object") continue;
    const item = block as Record<string, unknown>;
    const type = typeof item.type === "string" ? item.type.trim() : "";
    if (type === "text" && typeof item.text === "string") {
      parts.push(item.text);
      continue;
    }
    if (type === "image" || type === "audio") {
      const mime =
        typeof item.mimeType === "string" && item.mimeType.trim()
          ? item.mimeType.trim()
          : type;
      parts.push(`[${mime}]`);
      continue;
    }
    if (type === "resource") {
      const res =
        item.resource && typeof item.resource === "object"
          ? (item.resource as Record<string, unknown>)
          : undefined;
      if (res && typeof res.text === "string" && res.text.trim()) {
        parts.push(res.text);
        continue;
      }
      const mime =
        res && typeof res.mimeType === "string" && res.mimeType.trim()
          ? res.mimeType.trim()
          : undefined;
      const uri =
        res && typeof res.uri === "string" && res.uri.trim() ? res.uri.trim() : undefined;
      parts.push(mime ? `[${mime}]` : uri ? `[resource:${uri}]` : "[resource]");
      continue;
    }
    if (type === "resource_link") {
      const mime =
        typeof item.mimeType === "string" && item.mimeType.trim()
          ? item.mimeType.trim()
          : undefined;
      parts.push(mime ? `[${mime}]` : "[resource_link]");
      continue;
    }
    if (type) {
      parts.push(`[${type}]`);
    }
  }
  return parts.join("\n");
}

function normalizeSessionIds(rawSessionId?: string): { sessionId: string; sid: string } {
  const trimmed = typeof rawSessionId === "string" ? rawSessionId.trim() : "";
  if (!trimmed || trimmed === "stdio") {
    return { sessionId: "stdio", sid: "stdio" };
  }
  return {
    sessionId: trimmed,
    sid: trimmed.slice(0, 8),
  };
}

export class ToolCallStore {
  private readonly maxRecords: number;
  private readonly maxPreviewBytes: number;
  private readonly now: () => number;
  private readonly records: ToolCallRecord[] = [];
  private readonly byId = new Map<string, ToolCallRecord>();
  private seq = 0;

  constructor(options?: ToolCallStoreOptions) {
    this.maxRecords = Math.max(1, options?.maxRecords ?? MAX_TOOL_CALL_RECORDS);
    this.maxPreviewBytes = Math.max(64, options?.maxPreviewBytes ?? MAX_PREVIEW_BYTES);
    this.now = options?.now ?? Date.now;
  }

  /** 记录一次工具调用开始（status = "running"），返回新建记录的快照 */
  start(input: ToolCallStartInput): ToolCallRecord {
    const id = `tc-${++this.seq}`;
    const { sessionId, sid } = normalizeSessionIds(input.sessionId);
    const startedAt = input.startedAt ?? this.now();
    const formattedArgs = formatArgsJson(input.arguments);
    const { text: args, truncated: argsTruncated } = sanitizeAndCap(
      formattedArgs,
      this.maxPreviewBytes,
    );
    const upstreamId = input.upstreamId?.trim() || undefined;
    const targetId = input.targetId?.trim() || undefined;

    const record: ToolCallRecord = {
      id,
      sessionId,
      sid,
      tool: input.tool,
      source: input.source,
      ...(upstreamId ? { upstreamId } : {}),
      ...(targetId ? { targetId } : {}),
      status: "running",
      startedAt,
      args,
      ...(argsTruncated ? { argsTruncated: true } : {}),
    };

    this.records.push(record);
    this.byId.set(id, record);
    if (this.records.length > this.maxRecords) {
      const evicted = this.records.splice(0, this.records.length - this.maxRecords);
      for (const item of evicted) {
        this.byId.delete(item.id);
      }
    }
    return { ...record };
  }

  /** 结束指定工具调用记录，填充耗时、状态与脱敏截断后的结果预览 */
  finish(id: string, input: ToolCallFinishInput = {}): ToolCallRecord | undefined {
    const record = this.byId.get(id);
    if (!record) return undefined;

    const endedAt = input.endedAt ?? this.now();
    const durationMs = Math.max(0, endedAt - record.startedAt);
    const upstreamId = input.upstreamId?.trim() || undefined;
    const targetId = input.targetId?.trim() || undefined;
    if (upstreamId) {
      record.upstreamId = upstreamId;
    }
    if (targetId) {
      record.targetId = targetId;
    }

    const hasThrownError = input.error !== undefined;
    const isErr =
      hasThrownError ||
      input.isError === true ||
      input.result?.isError === true;

    let rawPreview: string;
    if (input.resultPreview !== undefined) {
      rawPreview = input.resultPreview;
    } else if (hasThrownError) {
      rawPreview =
        input.error instanceof Error ? input.error.message : String(input.error);
    } else if (input.result) {
      rawPreview = extractResultContentPreview(input.result.content);
    } else {
      rawPreview = "";
    }

    const { text: preview, truncated } = sanitizeAndCap(rawPreview, this.maxPreviewBytes);

    record.status = isErr ? "error" : "ok";
    record.endedAt = endedAt;
    record.durationMs = durationMs;
    record.resultPreview = preview;
    if (truncated) {
      record.resultTruncated = true;
    } else {
      delete record.resultTruncated;
    }
    record.isError = isErr;

    return { ...record };
  }

  /** 将指定会话名下所有仍处于 running 的工具调用闭合为 error */
  abortSession(sessionId: string, reason = "会话已终止"): number {
    const trimmed = sessionId.trim();
    if (!trimmed) return 0;
    const endedAt = this.now();
    const { text: safeReason, truncated } = sanitizeAndCap(reason, this.maxPreviewBytes);
    let count = 0;
    for (const record of this.records) {
      if (record.status !== "running") continue;
      if (record.sessionId !== trimmed && record.sid !== trimmed) continue;
      record.status = "error";
      record.endedAt = endedAt;
      record.durationMs = Math.max(0, endedAt - record.startedAt);
      record.resultPreview = safeReason;
      if (truncated) {
        record.resultTruncated = true;
      }
      record.isError = true;
      count += 1;
    }
    return count;
  }

  /** 将全部仍处于 running 的工具调用闭合为 error */
  abortAll(reason = "服务已停止"): number {
    const endedAt = this.now();
    const { text: safeReason, truncated } = sanitizeAndCap(reason, this.maxPreviewBytes);
    let count = 0;
    for (const record of this.records) {
      if (record.status !== "running") continue;
      record.status = "error";
      record.endedAt = endedAt;
      record.durationMs = Math.max(0, endedAt - record.startedAt);
      record.resultPreview = safeReason;
      if (truncated) {
        record.resultTruncated = true;
      }
      record.isError = true;
      count += 1;
    }
    return count;
  }

  /** 按会话、状态、关键词查询最近 N 条记录（按 startedAt 升序返回） */
  query(options?: ToolCallQueryOptions): ToolCallRecord[] {
    const sidFilters = new Set<string>();
    if (options?.sid?.trim()) {
      sidFilters.add(options.sid.trim());
    }
    if (Array.isArray(options?.sids)) {
      for (const item of options.sids) {
        if (typeof item === "string" && item.trim()) {
          sidFilters.add(item.trim());
        }
      }
    }
    const filterTokens = sidFilters.size > 0 ? Array.from(sidFilters) : null;
    const statusFilter = options?.status;
    const needle = options?.q?.trim().toLowerCase() || "";
    const limit = Math.max(
      1,
      Math.min(this.maxRecords, options?.limit ?? DEFAULT_TOOL_CALL_LIMIT),
    );

    let matched = this.records;
    if (filterTokens || statusFilter || needle) {
      matched = this.records.filter((rec) => {
        if (filterTokens) {
          const hit = filterTokens.some(
            (tok) =>
              rec.sessionId === tok ||
              rec.sid === tok ||
              (tok.length >= 8 && rec.sessionId.startsWith(tok)),
          );
          if (!hit) return false;
        }
        if (statusFilter && rec.status !== statusFilter) {
          return false;
        }
        if (needle) {
          const haystack = [
            rec.id,
            rec.tool,
            rec.sid,
            rec.sessionId,
            rec.source,
            rec.upstreamId ?? "",
            rec.targetId ?? "",
            rec.args,
            rec.resultPreview ?? "",
          ]
            .join("\n")
            .toLowerCase();
          if (!haystack.includes(needle)) return false;
        }
        return true;
      });
    }

    const sorted = [...matched].sort((a, b) => a.startedAt - b.startedAt);
    return sorted.slice(-limit).map((rec) => ({ ...rec }));
  }
}

export function createToolCallStore(options?: ToolCallStoreOptions): ToolCallStore {
  return new ToolCallStore(options);
}

export const defaultToolCallStore = createToolCallStore();
