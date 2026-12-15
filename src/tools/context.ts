import { z } from "zod";
import type { AppConfig } from "../config.js";
import { configuredShellLabel, hostOsLabel } from "../shell.js";
import { logDebug, logEvent, logWarn, summarizeText } from "../log.js";
import type { LogFieldValue, LogLevel } from "../log.js";
import type { IssueMediaLinkInput } from "../mediaLinks.js";
import { truncateMiddleUtf8 } from "../errorFormat.js";
import { mergeWebSessionMeta } from "../webSessionMeta.js";
import type { SessionWebMeta, WebSessionInput } from "../webSessionMeta.js";
import {
  displayPath,
  isLexicallyWithin,
  matchAllowedPath,
  resolveOptionalDir,
  resolveRequiredFileTarget,
} from "../sandboxPath.js";

/** glob/grep 的 pattern 日志截断上限 */
export const MAX_PATTERN_LOG_CHARS = 80;
/** bash/job_start 的命令日志截断上限 */
export const MAX_CMD_LOG_CHARS = 120;
/** 错误原因摘要截断上限 */
export const MAX_ERR_LOG_CHARS = 160;
/** 标准 MCP 工具注解：全部 9 个工具显式声明，避免客户端回退到最保守假设 */
export const READ_ONLY_ANNOTATIONS = {
  readOnlyHint: true,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: false,
} as const;
export const WRITE_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: true,
  idempotentHint: false,
  openWorldHint: false,
} as const;
export const EDIT_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: false,
  idempotentHint: false,
  openWorldHint: false,
} as const;
export const EXEC_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: true,
  idempotentHint: false,
  openWorldHint: true,
} as const;
export const JOB_KILL_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: true,
  idempotentHint: true,
  openWorldHint: false,
} as const;
export const TARGET_BIND_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: false,
} as const;

/** 与执行层对齐的共享阈值常量，用于工具描述与 schema 校验同源拼接 */
export const DEFAULT_READ_FILE_LIMIT = 2_000;
export const DEFAULT_READ_DIR_LIMIT = 200;
export const MAX_READ_LIMIT = 2_000;
export const MIN_BASH_TIMEOUT_MS = 1_000;
export const MAX_BASH_TIMEOUT_MS = 600_000;
export const MAX_GREP_CONTEXT = 10;
export const DEFAULT_SEARCH_LIMIT = 100;
export const MAX_SEARCH_LIMIT = 1_000;
export const MAX_JOB_WAIT_MS = 30_000;
export const DEFAULT_JOB_WAIT_MS = 5_000;
export const REGEX_META_RE = /[()[\]{}.$^+*?\\|]/;

export interface RegisterToolsOptions {
  /** HTTP 传输下返回当前会话 id；stdio 下省略，日志记为 stdio */
  sessionId?: () => string | undefined;
  /** 对外公网地址（隧道地址优先），用于拼 serverInfo.icons 的可访问 URL */
  baseUrl?: string;
  /** 实时签发临时媒体链的回调（仅 HTTP 传输注入；无活跃公网隧道或 stdio 模式下返回 null） */
  issueMediaLink?: (input: IssueMediaLinkInput) => { url: string; expiresAt: number } | null;
  /** 读取当前会话绑定的工作目标 ID（HTTP 由 SessionRegistry 注入；stdio 省略时在闭包内维护） */
  getSessionTarget?: () => string | undefined;
  /** 切换或清除当前会话绑定的工作目标 ID */
  setSessionTarget?: (targetId: string | null) => void;
  /** 读取当前会话关联的网页对话元数据 */
  getSessionMeta?: () => SessionWebMeta | undefined;
  /** 更新或清除当前会话关联的网页对话元数据 */
  setSessionMeta?: (patch: WebSessionInput | null) => void;
}

/**
 * 面板「可用工具」卡用的短说明。名称必须与下面 registerTools 注册的一一对应，
 * tests/panel.test.ts 会拿它跟 MCP 客户端列出来的清单比对，防止两处漂移。
 */
export const TOOL_SUMMARY: ReadonlyArray<{ name: string; summary: string }> = [
  { name: "read", summary: "读文本、位图/PDF 或列目录" },
  { name: "write", summary: "覆盖写文件，自动建父目录" },
  { name: "edit", summary: "按上下文替换文件片段" },
  { name: "bash", summary: "在沙箱里跑命令" },
  { name: "glob", summary: "按通配符找文件" },
  { name: "grep", summary: "按正则搜内容" },
  { name: "job_start", summary: "起后台长任务" },
  { name: "job_output", summary: "读后台任务输出" },
  { name: "job_kill", summary: "结束后台任务" },
  { name: "target_bind", summary: "查看、切换或清除当前会话的工作目标" },
];

export type TextResult = { content: Array<{ type: "text"; text: string }>; isError?: boolean };

export interface ToolExtra {
  sessionId?: string;
}

export function ok(text: string): TextResult {
  return { content: [{ type: "text", text }] };
}

export function fail(message: string): TextResult {
  return { content: [{ type: "text", text: message }], isError: true };
}

/** 协议层仅截断自身抛出的入参/运行错误；执行层错误已在 Rust 侧截断，直接透传避免双重截断 */
export function formatCaughtError(err: unknown): string {
  const message = err instanceof Error ? err.message : String(err);
  if (typeof err === "object" && err !== null && (err as { fromExecutor?: boolean }).fromExecutor === true) {
    return message;
  }
  return truncateMiddleUtf8(message);
}

export function shortSid(extra: ToolExtra | undefined, options: RegisterToolsOptions | undefined): string {
  const raw = extra?.sessionId ?? options?.sessionId?.();
  return raw ? raw.slice(0, 8) : "stdio";
}

export function safeDisplayFile(root: string, filePath: string, secret: string): string {
  try {
    const target = resolveRequiredFileTarget(root, filePath);
    return displayPath(root, target.path);
  } catch {
    return summarizeText(filePath, MAX_PATTERN_LOG_CHARS, secret);
  }
}

export function safeDisplayDir(root: string, dirInput: string | undefined, secret: string): string {
  try {
    return displayPath(root, resolveOptionalDir(root, dirInput));
  } catch {
    return summarizeText(dirInput ?? ".", MAX_PATTERN_LOG_CHARS, secret);
  }
}

export function formatElapsedMs(ms: number): string {
  return ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;
}

/** 二进制体积格式化（B / KiB / MiB），正确处理 1023.5–1024 KiB 进位边界避免输出 1024 KiB */
export function formatBinaryBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const kib = bytes / 1024;
  if (kib < 1024) {
    const roundedKib = kib < 10 ? Number(kib.toFixed(1)) : Math.round(kib);
    if (roundedKib < 1024) {
      return kib < 10 ? `${roundedKib.toFixed(1)} KiB` : `${roundedKib} KiB`;
    }
  }
  const mib = bytes / (1024 * 1024);
  return `${mib.toFixed(mib < 10 ? 2 : 1)} MiB`;
}

/** 全部 9 个工具统一启用严格对象校验：导出 additionalProperties: false，并在传错键名时直接回显未知键名（不回显值） */
export function strictInputSchema<T extends z.ZodRawShape>(shape: T) {
  return z.object(shape).strict();
}

export interface ResolvedExecutionTarget {
  root: string;
  targetId?: string;
  nodeId: string;
  scope: string;
}

export const TARGET_ID_SCHEMA = z
  .string()
  .optional()
  .describe("可选工作目标 ID（临时覆盖当前会话绑定，省略则沿用会话绑定或默认沙箱根）");

export function createToolsRuntime(config: AppConfig, options?: RegisterToolsOptions) {
  const shellLabel = configuredShellLabel(config.shell);
  const osLabel = hostOsLabel();
  const envSuffix = `（沙箱根：${config.root}｜系统：${osLabel}｜Shell：${shellLabel}）`;
  const defaultTimeoutSec = Math.round(config.defaultTimeoutMs / 1000);
  let localTargetId: string | undefined;
  let localWebMeta: SessionWebMeta = {};
  const getSessionTarget = options?.getSessionTarget ?? (() => localTargetId);
  const setSessionTarget =
    options?.setSessionTarget ??
    ((targetId: string | null) => {
      localTargetId = targetId ?? undefined;
    });
  const getSessionMeta = options?.getSessionMeta ?? (() => localWebMeta);
  const setSessionMeta =
    options?.setSessionMeta ??
    ((patch: WebSessionInput | null) => {
      localWebMeta = mergeWebSessionMeta(localWebMeta, patch);
    });

  function formatWebMetaLines(meta: SessionWebMeta | undefined): string[] {
    if (!meta) return [];
    const lines: string[] = [];
    const summaryParts: string[] = [];
    if (meta.webProvider) summaryParts.push(meta.webProvider);
    if (meta.webChatId) summaryParts.push(meta.webChatId);
    if (meta.webTitle) summaryParts.push(meta.webTitle);
    if (summaryParts.length > 0) {
      lines.push(`网页对话：${summaryParts.join(" · ")}`);
    }
    if (meta.webUrl) {
      lines.push(`直达链接：${meta.webUrl}`);
    }
    return lines;
  }

  /**
   * 附加外部授权目录解析：当工具收到落在当前目标根之外的绝对路径时，
   * 若命中 config.allowedPaths 则在遵守只读约束的前提下切换为该授权目录交由 Rust 验根。
   */
  function resolveAccessRoot(baseRoot: string, absPath: string, access: "read" | "write"): string {
    if (isLexicallyWithin(baseRoot, absPath)) return baseRoot;
    const matched = matchAllowedPath(absPath, config.allowedPaths);
    if (!matched) return baseRoot;
    if (access === "write" && matched.readonly) {
      throw new Error(
        `外部授权目录 "${matched.path}" 为只读模式，禁止写入或执行命令；如需修改请在面板取消只读勾选。`,
      );
    }
    return matched.path;
  }

  function resolveExecutionTarget(explicitTargetId?: string): ResolvedExecutionTarget {
    const explicit = explicitTargetId?.trim() || undefined;
    const sessionBound = getSessionTarget()?.trim() || undefined;
    const chosenId = explicit ?? sessionBound;
    const configuredTargets = config.targets ?? {};
    const availableIds = Object.keys(configuredTargets);

    if (chosenId !== undefined) {
      const target = Object.prototype.hasOwnProperty.call(configuredTargets, chosenId)
        ? configuredTargets[chosenId]
        : undefined;
      if (!target) {
        const availText =
          availableIds.length > 0
            ? `当前可用目标：${availableIds.join("、")}`
            : "当前未配置任何目标（config.targets 为空）";
        throw new Error(
          `工作目标 "${chosenId}" 不存在。${availText}；请使用 target_bind 切换或清除绑定，或检查 target_id 参数。`,
        );
      }
      if (target.nodeId !== "local") {
        throw new Error(
          `工作目标 "${target.id}" 位于远端节点 "${target.nodeId}"，远端节点路由将在 Phase 2 支持。`,
        );
      }
      return {
        root: target.path,
        targetId: target.id,
        nodeId: target.nodeId,
        scope: target.id,
      };
    }

    if (config.requireTargetBinding === true) {
      const availText =
        availableIds.length > 0
          ? `当前可用目标：${availableIds.join("、")}。`
          : "当前尚未配置任何目标，请先在面板或 config.json 中添加目标。";
      throw new Error(
        `当前服务已开启强制目标绑定（requireTargetBinding），请先调用 target_bind 绑定工作目标，或在工具参数中显式传入 target_id。${availText}`,
      );
    }

    return {
      root: config.root,
      targetId: undefined,
      nodeId: "local",
      scope: config.root,
    };
  }

  function previewRootForLog(explicitTargetId?: string): string {
    const chosenId = explicitTargetId?.trim() || getSessionTarget()?.trim() || undefined;
    const configuredTargets = config.targets;
    if (chosenId && configuredTargets && Object.prototype.hasOwnProperty.call(configuredTargets, chosenId)) {
      const target = configuredTargets[chosenId];
      if (target && target.nodeId === "local") {
        return target.path;
      }
    }
    return config.root;
  }

  function formatTargetsList(): string {
    const entries = Object.values(config.targets ?? {});
    if (entries.length === 0) {
      return "可用目标：无（尚未在 config.json 或面板中配置 targets）";
    }
    const lines = entries.map((t) => {
      const labelPart = t.label ? ` (${t.label})` : "";
      const nodePart = t.nodeId !== "local" ? ` [节点: ${t.nodeId}]` : "";
      return `- ${t.id}${labelPart}: ${t.path}${nodePart}`;
    });
    return `可用目标（共 ${entries.length} 个）：\n${lines.join("\n")}`;
  }
  function beginTool(
    tool: string,
    extra: ToolExtra | undefined,
    targetFields: Record<string, LogFieldValue>,
  ) {
    const sid = shortSid(extra, options);
    const startedAt = Date.now();
    logDebug("tool.start", { sid, tool, ...targetFields });
    return {
      ok(text: string, resultFields?: Record<string, LogFieldValue>, level: LogLevel = "info"): TextResult {
        logEvent(level, "tool.ok", {
          sid,
          tool,
          ...targetFields,
          ...resultFields,
          ms: Date.now() - startedAt,
        });
        return ok(text);
      },
      fail(message: string, resultFields?: Record<string, LogFieldValue>): TextResult {
        logWarn("tool.err", {
          sid,
          tool,
          ...targetFields,
          ...resultFields,
          ms: Date.now() - startedAt,
          err: summarizeText(message, MAX_ERR_LOG_CHARS, config.token),
        });
        return fail(message);
      },
    };
  }

  return {
    config,
    options,
    osLabel,
    envSuffix,
    defaultTimeoutSec,
    getSessionTarget,
    setSessionTarget,
    getSessionMeta,
    setSessionMeta,
    formatWebMetaLines,
    resolveAccessRoot,
    resolveExecutionTarget,
    previewRootForLog,
    formatTargetsList,
    beginTool,
  };
}

export type ToolsRuntime = ReturnType<typeof createToolsRuntime>;
