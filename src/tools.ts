import path from "node:path";
import { z } from "zod";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import type { AppConfig } from "./config.js";
import { getExecutor } from "./executor.js";
import { configuredShellLabel, hostOsLabel } from "./shell.js";
import { getRuntimeIdentity } from "./status.js";
import { logDebug, logEvent, logWarn, summarizeText } from "./log.js";
import type { LogFieldValue, LogLevel } from "./log.js";
import { MEDIA_LINK_TTL_SECONDS } from "./mediaLinks.js";
import type { IssueMediaLinkInput } from "./mediaLinks.js";
import { truncateMiddleUtf8 } from "./errorFormat.js";
import { mergeWebSessionMeta } from "./webSessionMeta.js";
import type { SessionWebMeta, WebSessionInput } from "./webSessionMeta.js";
import {
  displayPath,
  isLexicallyWithin,
  matchAllowedPath,
  resolveOptionalDir,
  resolveRequiredFileTarget,
} from "./sandboxPath.js";

/** glob/grep 的 pattern 日志截断上限 */
const MAX_PATTERN_LOG_CHARS = 80;
/** bash/job_start 的命令日志截断上限 */
const MAX_CMD_LOG_CHARS = 120;
/** 错误原因摘要截断上限 */
const MAX_ERR_LOG_CHARS = 160;
/** 标准 MCP 工具注解：全部 9 个工具显式声明，避免客户端回退到最保守假设 */
const READ_ONLY_ANNOTATIONS = {
  readOnlyHint: true,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: false,
} as const;
const WRITE_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: true,
  idempotentHint: false,
  openWorldHint: false,
} as const;
const EDIT_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: false,
  idempotentHint: false,
  openWorldHint: false,
} as const;
const EXEC_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: true,
  idempotentHint: false,
  openWorldHint: true,
} as const;
const JOB_KILL_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: true,
  idempotentHint: true,
  openWorldHint: false,
} as const;
const TARGET_BIND_ANNOTATIONS = {
  readOnlyHint: false,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: false,
} as const;

/** 与执行层对齐的共享阈值常量，用于工具描述与 schema 校验同源拼接 */
const DEFAULT_READ_FILE_LIMIT = 2_000;
const DEFAULT_READ_DIR_LIMIT = 200;
const MAX_READ_LIMIT = 2_000;
const MIN_BASH_TIMEOUT_MS = 1_000;
const MAX_BASH_TIMEOUT_MS = 600_000;
const MAX_GREP_CONTEXT = 10;
const DEFAULT_SEARCH_LIMIT = 100;
const MAX_SEARCH_LIMIT = 1_000;
const MAX_JOB_WAIT_MS = 30_000;
const DEFAULT_JOB_WAIT_MS = 5_000;
const REGEX_META_RE = /[()[\]{}.$^+*?\\|]/;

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

type TextResult = { content: Array<{ type: "text"; text: string }>; isError?: boolean };

interface ToolExtra {
  sessionId?: string;
}

function ok(text: string): TextResult {
  return { content: [{ type: "text", text }] };
}

function fail(message: string): TextResult {
  return { content: [{ type: "text", text: message }], isError: true };
}

/** 协议层仅截断自身抛出的入参/运行错误；执行层错误已在 Rust 侧截断，直接透传避免双重截断 */
function formatCaughtError(err: unknown): string {
  const message = err instanceof Error ? err.message : String(err);
  if (typeof err === "object" && err !== null && (err as { fromExecutor?: boolean }).fromExecutor === true) {
    return message;
  }
  return truncateMiddleUtf8(message);
}

function shortSid(extra: ToolExtra | undefined, options: RegisterToolsOptions | undefined): string {
  const raw = extra?.sessionId ?? options?.sessionId?.();
  return raw ? raw.slice(0, 8) : "stdio";
}

function safeDisplayFile(root: string, filePath: string, secret: string): string {
  try {
    const target = resolveRequiredFileTarget(root, filePath);
    return displayPath(root, target.path);
  } catch {
    return summarizeText(filePath, MAX_PATTERN_LOG_CHARS, secret);
  }
}

function safeDisplayDir(root: string, dirInput: string | undefined, secret: string): string {
  try {
    return displayPath(root, resolveOptionalDir(root, dirInput));
  } catch {
    return summarizeText(dirInput ?? ".", MAX_PATTERN_LOG_CHARS, secret);
  }
}

function formatElapsedMs(ms: number): string {
  return ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;
}

/** 二进制体积格式化（B / KiB / MiB），正确处理 1023.5–1024 KiB 进位边界避免输出 1024 KiB */
function formatBinaryBytes(bytes: number): string {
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
function strictInputSchema<T extends z.ZodRawShape>(shape: T) {
  return z.object(shape).strict();
}

interface ResolvedExecutionTarget {
  root: string;
  targetId?: string;
  nodeId: string;
  scope: string;
}

const TARGET_ID_SCHEMA = z
  .string()
  .optional()
  .describe("可选工作目标 ID（临时覆盖当前会话绑定，省略则沿用会话绑定或默认沙箱根）");

export function registerTools(
  server: McpServer,
  config: AppConfig,
  options?: RegisterToolsOptions,
): void {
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

  server.registerTool(
    "read",
    {
      title: "Read file or directory",
      description: `读取文本文件（带行号，行号前缀非文件内容）、常见位图或 PDF（PNG / JPEG / WebP / GIF / PDF，通过临时媒体链下载）或列出目录直属子项（目录优先带 /，包含隐藏与 gitignore 条目）；大文件建议先用 grep 定位，支持 offset 与 limit 分页，列沙箱根传当前目录${envSuffix}。`,
      annotations: READ_ONLY_ANNOTATIONS,
      inputSchema: strictInputSchema({
        path: z.string().describe("文件或目录路径，可传相对沙箱根路径或绝对路径（列沙箱根传 \".\"）"),
        offset: z
          .number()
          .int()
          .refine((n) => n !== 0, "offset 不能为 0")
          .optional()
          .describe("起始行号或目录项序号（省略则从第 1 项开始；仅文件支持负数从末尾倒数，如 -50）"),
        limit: z
          .number()
          .int()
          .min(1)
          .max(MAX_READ_LIMIT)
          .optional()
          .describe(
            `最多读取多少行或目录项（省略则文件默认 ${DEFAULT_READ_FILE_LIMIT}、目录默认 ${DEFAULT_READ_DIR_LIMIT}，上限 ${MAX_READ_LIMIT}）`,
          ),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async ({ path: filePath, offset, limit, target_id }, extra) => {
      const logRoot = previewRootForLog(target_id);
      const trace = beginTool("read", extra, {
        path: safeDisplayFile(logRoot, filePath, config.token),
        offset,
        limit,
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const target = resolveRequiredFileTarget(resolved.root, filePath);
        const effectiveRoot = resolveAccessRoot(target.root, target.path, "read");
        const response = await getExecutor().read({
          root: effectiveRoot,
          path: target.path,
          offset,
          limit,
          maxOutputBytes: config.maxOutputBytes,
        });
        const relPath = displayPath(resolved.root, target.path);
        if (response.kind === "directory") {
          const reqOffset = offset ?? 1;
          const dirScopeNote = "包含隐藏与 gitignore 条目";
          if (response.total_entries === 0) {
            return trace.ok(`[目录 ${relPath} | 共 0 项（空目录，${dirScopeNote}）]`, {
              entries: "0/0",
            });
          }
          if (response.end_entry === 0) {
            return trace.ok(
              `[目录 ${relPath} | 共 ${response.total_entries} 项（${dirScopeNote}），offset=${reqOffset} 超出末尾]`,
              { entries: `0/${response.total_entries}` },
            );
          }
          const base = `第 ${response.start_entry}-${response.end_entry} 项，共 ${response.total_entries} 项（${dirScopeNote}）`;
          const notes: string[] = [];
          if (response.omitted_entries > 0) {
            notes.push(`输出超过字节上限，还有 ${response.omitted_entries} 项未显示`);
          }
          if (response.end_entry < response.total_entries) {
            notes.push(`用 offset=${response.end_entry + 1} 继续`);
          }
          const header =
            notes.length > 0
              ? `[目录 ${relPath} | ${base}；${notes.join("；")}]`
              : `[目录 ${relPath} | ${base}]`;
          const text =
            response.entries.length > 0 ? `${header}\n${response.entries.join("\n")}` : header;
          return trace.ok(text, {
            entries: `${response.start_entry}-${response.end_entry}/${response.total_entries}`,
          });
        }
        if (response.kind === "media") {
          const displayRel = response.auto_matched_path ?? relPath;
          const mediaTargetPath = response.auto_matched_path
            ? path.resolve(resolved.root, response.auto_matched_path)
            : target.path;
          const sizeLabel = formatBinaryBytes(response.bytes);
          const extraNotes: string[] = [];
          if (response.auto_matched_path) {
            extraNotes.push("已按相似文件名自动匹配");
          }
          if (offset !== undefined || limit !== undefined) {
            extraNotes.push("已忽略 offset/limit");
          }
          const issued =
            options?.issueMediaLink?.({
              targetPath: mediaTargetPath,
              relPath: displayRel,
              mimeType: response.mime_type,
              expectedBytes: response.bytes,
              root: effectiveRoot,
              nodeId: resolved.nodeId,
            }) ?? null;
          if (!issued) {
            const header =
              extraNotes.length > 0
                ? `[媒体 ${displayRel} | ${response.mime_type} | ${sizeLabel}；${extraNotes.join("；")}]`
                : `[媒体 ${displayRel} | ${response.mime_type} | ${sizeLabel}]`;
            const hint =
              "当前未启用公网隧道，无法生成临时媒体链；请先在面板启用公网隧道后重试。";
            return trace.ok(`${header}\n${hint}`, {
              kind: "media",
              mime: response.mime_type,
              bytes: response.bytes,
              no_tunnel: true,
            });
          }
          const notes = [`临时媒体链 ${MEDIA_LINK_TTL_SECONDS} 秒内有效，单次拉取即焚`, ...extraNotes];
          const header = `[媒体 ${displayRel} | ${response.mime_type} | ${sizeLabel}；${notes.join("；")}]`;
          const body = [
            `临时媒体链：${issued.url}`,
            "请使用合规 User-Agent（包含 Google-Agent）直接下载，下载后可直接原生查看图片/PDF；查看完毕后请立即删除远程临时副本，后续有需要时再重新调用 read 拉取。",
          ].join("\n");
          return trace.ok(`${header}\n${body}`, {
            kind: "media",
            mime: response.mime_type,
            bytes: response.bytes,
            ttl_s: MEDIA_LINK_TTL_SECONDS,
          });
        }
        const displayRel = response.auto_matched_path ?? relPath;
        const metaNotes: string[] = [];
        if (response.auto_matched_path) {
          metaNotes.push("已按相似文件名自动匹配");
        }
        if (response.has_bom) {
          metaNotes.push("UTF-8 BOM");
        }
        if (response.has_crlf) {
          metaNotes.push("CRLF");
        }
        if (response.total_lines === 0) {
          const emptyBase =
            offset !== undefined && offset > 1
              ? `共 0 行（空文件，请求 offset=${offset} 超出末尾）`
              : "共 0 行（空文件）";
          const emptyHeader =
            metaNotes.length > 0
              ? `[文件 ${displayRel} | ${emptyBase}；${metaNotes.join("；")}]`
              : `[文件 ${displayRel} | ${emptyBase}]`;
          return trace.ok(emptyHeader, { lines: "0/0" });
        }
        const base = `第 ${response.start_line}-${response.end_line} 行，共 ${response.total_lines} 行`;
        const notes: string[] = [...metaNotes];
        if (typeof response.offset_fallback_from === "number") {
          notes.push(`请求 offset=${response.offset_fallback_from} 超出末尾，已自动回退读取末尾`);
        }
        const singleLineTruncated = (response.truncated_line_bytes ?? 0) > 0;
        if (singleLineTruncated) {
          const origBytes = response.oversized_line_bytes ?? 0;
          notes.push(
            `第 ${response.start_line} 行单行 ${origBytes} 字节超过字节上限，已摘录前段（省略 ${response.truncated_line_bytes} 字节）`,
          );
        } else if (typeof response.oversized_next_line === "number") {
          notes.push(
            `第 ${response.oversized_next_line} 行单行超过字节上限，已停在上一行；用 offset=${response.oversized_next_line} 单独查看该行`,
          );
        } else if (response.omitted_lines > 0) {
          notes.push(`输出超过字节上限，还有 ${response.omitted_lines} 行未显示`);
        }
        if (
          response.end_line < response.total_lines &&
          typeof response.oversized_next_line !== "number"
        ) {
          notes.push(`用 offset=${response.end_line + 1} 继续`);
        }
        const header =
          notes.length > 0
            ? `[文件 ${displayRel} | ${base}；${notes.join("；")}]`
            : `[文件 ${displayRel} | ${base}]`;
        const text = response.content ? `${header}\n${response.content}` : header;
        return trace.ok(text, {
          lines: `${response.start_line}-${response.end_line}/${response.total_lines}`,
        });
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "write",
    {
      title: "Write file",
      description:
        "把内容整体写入文件并覆盖原文件（沙箱内缺失的父目录会自动创建），仅用于新建或整文件重写，局部修改请改用 edit。",
      annotations: WRITE_ANNOTATIONS,
      inputSchema: strictInputSchema({
        path: z.string().describe("文件路径，可传相对沙箱根路径或绝对路径"),
        content: z.string().describe("完整文件内容"),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async ({ path: filePath, content, target_id }, extra) => {
      const logRoot = previewRootForLog(target_id);
      const trace = beginTool("write", extra, {
        path: safeDisplayFile(logRoot, filePath, config.token),
        bytes: Buffer.byteLength(content, "utf8"),
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const target = resolveRequiredFileTarget(resolved.root, filePath);
        const effectiveRoot = resolveAccessRoot(target.root, target.path, "write");
        const response = await getExecutor().write({
          root: effectiveRoot,
          path: target.path,
          content,
        });
        const action = response.created ? "已新建" : "已覆盖";
        const linesPart =
          typeof response.lines_written === "number" ? `，共 ${response.lines_written} 行` : "";
        return trace.ok(
          `${action} ${displayPath(resolved.root, target.path)}（${response.bytes_written} 字节${linesPart}）`,
          { bytes: response.bytes_written, lines: response.lines_written, created: response.created },
        );
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "edit",
    {
      title: "Edit file",
      description:
        "按上下文精确替换文件片段，old_string 必须在文件内唯一（否则失败并返回 isError: true），这是修改代码的默认方式；old_string 与 new_string 勿带 read 行号前缀，换行统一写 \\n（自动保留原文件行尾）。",
      annotations: EDIT_ANNOTATIONS,
      inputSchema: strictInputSchema({
        path: z.string().describe("文件路径，可传相对沙箱根路径或绝对路径"),
        old_string: z.string().describe("要被替换的原文，必须唯一且勿包含 read 行号前缀"),
        new_string: z.string().describe("替换后的内容，勿包含 read 行号前缀，换行统一写 \\n"),
        replace_all: z
          .boolean()
          .optional()
          .describe("为 true 时替换全部匹配（省略则默认 false，仅允许唯一匹配）"),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async ({ path: filePath, old_string, new_string, replace_all, target_id }, extra) => {
      const logRoot = previewRootForLog(target_id);
      const trace = beginTool("edit", extra, {
        path: safeDisplayFile(logRoot, filePath, config.token),
        old_len: old_string.length,
        new_len: new_string.length,
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const target = resolveRequiredFileTarget(resolved.root, filePath);
        const effectiveRoot = resolveAccessRoot(target.root, target.path, "write");
        const response = await getExecutor().edit({
          root: effectiveRoot,
          path: target.path,
          oldString: old_string,
          newString: new_string,
          replaceAll: replace_all,
        });
        const where =
          response.start_line === 0
            ? "文件已清空"
            : response.start_line === response.end_line
              ? `第 ${response.start_line} 行`
              : `第 ${response.start_line}-${response.end_line} 行`;
        const tierNote =
          response.match_tier === "unicode_normalized"
            ? "，经 Unicode 归一化匹配"
            : response.match_tier === "trailing_whitespace"
              ? "，经行尾空白容忍匹配"
              : "";
        const detail =
          response.replacements === 1
            ? `${where}，共 ${response.total_lines} 行${tierNote}`
            : `替换 ${response.replacements} 处，首处${where}，共 ${response.total_lines} 行${tierNote}`;
        const header = `已编辑 ${displayPath(resolved.root, target.path)}（${detail}）`;
        const text =
          response.replacements === 1 && response.snippet ? `${header}\n${response.snippet}` : header;
        return trace.ok(text, {
          replacements: response.replacements,
          lines: `${response.start_line}-${response.end_line}`,
        });
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "bash",
    {
      title: "Run command",
      description: `在沙箱内执行命令并返回输出与退出码，命令提前结束会立刻返回；普通命令省略 timeout_ms 即可（默认 ${defaultTimeoutSec} 秒超时自动转入后台任务并返回 job_id，传 kill_on_timeout: true 改为超时直接终止），输出已自动截断与落盘，不必手写 | head 或 | tail，长任务也可直接用 job_start${envSuffix}。`,
      annotations: EXEC_ANNOTATIONS,
      inputSchema: strictInputSchema({
        command: z.string().describe("要执行的命令"),
        cwd: z.string().optional().describe("执行目录（省略则默认沙箱根）"),
        timeout_ms: z
          .number()
          .int()
          .min(MIN_BASH_TIMEOUT_MS)
          .max(MAX_BASH_TIMEOUT_MS)
          .optional()
          .describe(
            `超时毫秒（${MIN_BASH_TIMEOUT_MS}-${MAX_BASH_TIMEOUT_MS}，省略则默认 ${config.defaultTimeoutMs}）`,
          ),
        kill_on_timeout: z
          .boolean()
          .optional()
          .describe("为 true 时超时立即终止进程树（省略则默认 false，超时自动转入后台任务）"),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async ({ command, cwd, timeout_ms, kill_on_timeout, target_id }, extra) => {
      const logRoot = previewRootForLog(target_id);
      const trace = beginTool("bash", extra, {
        cwd: safeDisplayDir(logRoot, cwd, config.token),
        cmd: summarizeText(command, MAX_CMD_LOG_CHARS, config.token),
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const dir = resolveOptionalDir(resolved.root, cwd);
        const effectiveRoot = resolveAccessRoot(resolved.root, dir, "write");
        const timeout = timeout_ms ?? config.defaultTimeoutMs;
        const response = await getExecutor().bash({
          command,
          root: effectiveRoot,
          cwd: dir,
          timeoutMs: timeout,
          maxOutputBytes: config.maxOutputBytes,
          killOnTimeout: kill_on_timeout,
          shell: config.shell,
          policy: config.commandPolicy,
          scope: resolved.scope,
        });
        const body = response.output ? `\n\n${response.output}` : "";
        if (response.promoted_to_job) {
          const nextOffset = response.next_offset ?? 0;
          const head = [
            `status: ${response.status}`,
            "promoted_to_job: true",
            `job_id: ${response.job_id}`,
          ];
          if (typeof response.elapsed_ms === "number") {
            head.push(`elapsed: ${formatElapsedMs(response.elapsed_ms)}`);
          }
          if (response.preview_truncated) {
            const totalBytes = response.total_bytes ?? 0;
            const totalLines = response.total_lines ?? 0;
            head.push(
              `note: 命令超过 ${timeout}ms 已自动转入后台任务继续运行（当前预览已截断，总计 ${totalBytes} 字节，共 ${totalLines} 行）；用 job_output(job_id="${response.job_id}", offset=0, wait_ms=${DEFAULT_JOB_WAIT_MS}, wait_for_exit=true) 从头分段读取完整输出，或用 job_kill(job_id="${response.job_id}") 终止；切勿在任务仍在运行时重复启动同一命令`,
            );
          } else {
            head.push(
              `note: 命令超过 ${timeout}ms 已自动转入后台任务继续运行；用 job_output(job_id="${response.job_id}", offset=${nextOffset}, wait_ms=${DEFAULT_JOB_WAIT_MS}, wait_for_exit=true) 续读后续输出，或用 job_kill(job_id="${response.job_id}") 终止；切勿在任务仍在运行时重复启动同一命令`,
            );
          }
          return trace.ok(`${head.join("\n")}${body}`, {
            promoted_to_job: true,
            job_id: response.job_id,
          });
        }
        if (response.timed_out) {
          const reason = response.terminated_reason ?? "timeout";
          const reasonText =
            reason === "timeout_job_limit"
              ? "运行中后台任务已达上限，无法转入后台，命令已终止"
              : "命令已终止";
          const head = [
            "status: exited",
            `timed_out: ${timeout}ms（${reasonText}）`,
            `terminated_reason: ${reason}`,
          ];
          if (typeof response.elapsed_ms === "number") {
            head.push(`elapsed: ${formatElapsedMs(response.elapsed_ms)}`);
          }
          if (response.active_jobs_text) {
            head.push(`当前运行中任务（可用 job_kill 终止）：\n${response.active_jobs_text}`);
          }
          return trace.ok(`${head.join("\n")}${body}`, {
            timed_out: true,
            terminated_reason: reason,
          });
        }
        const head = ["status: exited"];
        if (response.exit_code !== null) {
          head.push(`exit_code: ${response.exit_code}`);
        } else {
          head.push(`terminated_reason: ${response.terminated_reason ?? "terminated"}`);
        }
        if (typeof response.elapsed_ms === "number") {
          head.push(`elapsed: ${formatElapsedMs(response.elapsed_ms)}`);
        }
        if (response.job_id) {
          const totalBytes = response.total_bytes ?? 0;
          const linesNote =
            typeof response.total_lines === "number" ? `（共 ${response.total_lines} 行）` : "";
          head.push(`job_id: ${response.job_id}`);
          head.push(
            `truncated: 总计 ${totalBytes} 字节${linesNote}，下方仅展示头尾预览；用 job_output(job_id="${response.job_id}", offset=0) 分段读取完整输出`,
          );
          if (response.spill_capped) {
            head.push("spill_capped: 输出已达 10 MB 落盘上限，后续字节已省略");
          }
        }
        const exitedBody = response.output ? `\n\n${response.output}` : "\n\n（无输出）";
        return trace.ok(`${head.join("\n")}${exitedBody}`, {
          exit: response.exit_code ?? undefined,
          job_id: response.job_id,
        });
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "glob",
    {
      title: "Find files",
      description:
        "按通配符查找文件路径，遵循 gitignore 规则（默认包含隐藏文件，传 hidden: false 可排除，git 元数据目录始终排除），支持 limit 控制返回数量，返回按修改时间倒序的列表。",
      annotations: READ_ONLY_ANNOTATIONS,
      inputSchema: strictInputSchema({
        pattern: z.string().describe("通配符，例如 **/*.ts"),
        path: z.string().optional().describe("搜索起点目录（省略则默认沙箱根）"),
        hidden: z
          .boolean()
          .optional()
          .describe("是否包含隐藏文件与隐藏目录（省略则默认 true，.git 始终排除）"),
        limit: z
          .number()
          .int()
          .min(1)
          .max(MAX_SEARCH_LIMIT)
          .optional()
          .describe(
            `最多返回多少条路径（1-${MAX_SEARCH_LIMIT}，省略则默认 ${DEFAULT_SEARCH_LIMIT}）`,
          ),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async ({ pattern, path: searchPath, hidden, limit, target_id }, extra) => {
      const logRoot = previewRootForLog(target_id);
      const trace = beginTool("glob", extra, {
        path: safeDisplayDir(logRoot, searchPath, config.token),
        pattern: summarizeText(pattern, MAX_PATTERN_LOG_CHARS, config.token),
        limit,
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const dir = resolveOptionalDir(resolved.root, searchPath);
        const effectiveRoot = resolveAccessRoot(resolved.root, dir, "read");
        const response = await getExecutor().glob({
          root: effectiveRoot,
          path: dir,
          pattern,
          hidden,
          maxResults: limit,
        });
        if (response.paths.length === 0) {
          const recursiveHint =
            !pattern.includes("/") && !pattern.includes("\\") && !pattern.includes("**")
              ? `；该模式仅匹配搜索起点顶层，递归匹配请用 **/${pattern}`
              : "";
          return trace.ok(`没有匹配「${pattern}」的文件（已遵守 .gitignore${recursiveHint}）。`, {
            matches: 0,
          });
        }
        let text = response.paths.join("\n");
        if (response.truncated) {
          text += `\n\n共 ${response.total_matches} 个匹配，按修改时间从新到旧显示前 ${response.paths.length} 个，还有更多未显示；用更具体的 pattern、指定 path 或增大 limit 缩小或展开范围。`;
        } else {
          text += `\n\n共 ${response.total_matches} 个匹配。`;
        }
        return trace.ok(text, {
          matches: response.total_matches,
          truncated: response.truncated ? true : undefined,
        });
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "grep",
    {
      title: "Search content",
      description:
        "在文件内容里搜索正则或字面量，支持 content / files_with_matches / count 三种输出模式与 limit / hidden 开关，按文件分组返回结果，底层调用 ripgrep。",
      annotations: READ_ONLY_ANNOTATIONS,
      inputSchema: strictInputSchema({
        pattern: z.string().describe("正则表达式（传 literal: true 时按字面量匹配）"),
        path: z.string().optional().describe("搜索起点目录或单文件（省略则默认沙箱根）"),
        glob: z.string().optional().describe("限定文件范围，例如 *.ts（省略则不额外过滤）"),
        ignore_case: z.boolean().optional().describe("是否忽略大小写（省略则默认 false）"),
        literal: z
          .boolean()
          .optional()
          .describe("为 true 时按字面量搜索，不解析正则元字符（省略则默认 false）"),
        hidden: z
          .boolean()
          .optional()
          .describe("是否包含隐藏文件与隐藏目录（省略则默认 true，.git 始终排除）"),
        output_mode: z
          .enum(["content", "files_with_matches", "count"])
          .optional()
          .describe(
            "输出模式（省略则默认 content）：content 返回匹配行，files_with_matches 仅返回匹配文件路径，count 返回每文件匹配计数",
          ),
        context: z
          .number()
          .int()
          .min(0)
          .max(MAX_GREP_CONTEXT)
          .optional()
          .describe(
            `可选上下文行数（0-${MAX_GREP_CONTEXT}，省略则默认 0；上下文行用 line- 格式展示）`,
          ),
        limit: z
          .number()
          .int()
          .min(1)
          .max(MAX_SEARCH_LIMIT)
          .optional()
          .describe(
            `最多返回多少条匹配或文件数（1-${MAX_SEARCH_LIMIT}，省略则默认 ${DEFAULT_SEARCH_LIMIT}）`,
          ),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async (
      {
        pattern,
        path: searchPath,
        glob,
        ignore_case,
        literal,
        hidden,
        output_mode,
        context,
        limit,
        target_id,
      },
      extra,
    ) => {
      const logRoot = previewRootForLog(target_id);
      const trace = beginTool("grep", extra, {
        path: safeDisplayDir(logRoot, searchPath, config.token),
        pattern: summarizeText(pattern, MAX_PATTERN_LOG_CHARS, config.token),
        glob: glob ? summarizeText(glob, 40, config.token) : undefined,
        mode: output_mode,
        context: context && context > 0 ? context : undefined,
        limit,
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const dir = resolveOptionalDir(resolved.root, searchPath);
        const effectiveRoot = resolveAccessRoot(resolved.root, dir, "read");
        const mode = output_mode ?? "content";
        const response = await getExecutor().grep({
          root: effectiveRoot,
          path: dir,
          pattern,
          glob,
          ignoreCase: ignore_case,
          literal,
          hidden,
          outputMode: mode,
          context,
          maxResults: limit,
        });
        const zeroMatchHint = () => {
          const literalHint =
            !literal && REGEX_META_RE.test(pattern)
              ? "；pattern 含正则元字符，若想按原文搜索请传 literal: true"
              : "";
          return `没有匹配「${pattern}」的内容（已遵守 .gitignore；可尝试 ignore_case 或放宽 pattern${literalHint}）。`;
        };
        if (mode === "files_with_matches") {
          const files = response.files ?? [];
          if (files.length === 0) {
            return trace.ok(zeroMatchHint(), { matches: 0 });
          }
          let body = files.join("\n");
          if (response.truncated) {
            body += `\n\n已显示前 ${files.length} 个匹配文件，还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。`;
          } else {
            body += `\n\n共 ${files.length} 个匹配文件。`;
          }
          return trace.ok(body, {
            matches: files.length,
            truncated: response.truncated ? true : undefined,
          });
        }
        if (mode === "count") {
          const counts = response.counts ?? [];
          if (counts.length === 0) {
            return trace.ok(zeroMatchHint(), { matches: 0 });
          }
          const totalMatches =
            response.total_matches ?? counts.reduce((sum, item) => sum + item.count, 0);
          let body = counts.map((item) => `${item.path}: ${item.count}`).join("\n");
          if (response.truncated) {
            body += `\n\n已显示前 ${counts.length} 个匹配文件（已统计 ${totalMatches} 处匹配），还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。`;
          } else {
            body += `\n\n共 ${totalMatches} 处匹配，分布于 ${counts.length} 个文件。`;
          }
          return trace.ok(body, {
            matches: totalMatches,
            truncated: response.truncated ? true : undefined,
          });
        }
        if (response.matches.length === 0) {
          return trace.ok(zeroMatchHint(), { matches: 0 });
        }
        const matchCount = response.matches.filter((m) => !m.is_context).length;
        const sections: string[] = [];
        let currentPath: string | null = null;
        let currentLines: string[] = [];
        for (const m of response.matches) {
          if (m.path !== currentPath) {
            if (currentPath !== null) {
              sections.push(`${currentPath}\n${currentLines.join("\n")}`);
            }
            currentPath = m.path;
            currentLines = [];
          }
          const sep = m.is_context ? "-" : ":";
          const extraMatches =
            !m.is_context && m.line_truncated && (m.line_matches ?? 0) >= 2
              ? `（本行共 ${m.line_matches! >= 100 ? "100+" : m.line_matches} 处匹配，仅展示首处）`
              : "";
          currentLines.push(`  ${m.line}${sep}${extraMatches} ${m.text}`);
        }
        if (currentPath !== null) {
          sections.push(`${currentPath}\n${currentLines.join("\n")}`);
        }
        let body = sections.join("\n\n");
        if (response.truncated) {
          const reason = response.truncated_by_bytes
            ? `已达 50 KB 输出上限，已显示前 ${matchCount} 条匹配`
            : `已显示前 ${matchCount} 条匹配`;
          body += `\n\n${reason}，还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。`;
        } else {
          const fileCount = new Set(
            response.matches.filter((m) => !m.is_context).map((m) => m.path),
          ).size;
          body += `\n\n共 ${matchCount} 处匹配，分布于 ${fileCount} 个文件。`;
        }
        return trace.ok(body, {
          matches: matchCount,
          truncated: response.truncated ? true : undefined,
        });
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "job_start",
    {
      title: "Start background job",
      description: `在后台启动长任务（构建、测试、监听），立刻返回 job_id，随后用 job_output 查看进度${envSuffix}。`,
      annotations: EXEC_ANNOTATIONS,
      inputSchema: strictInputSchema({
        command: z.string().describe("要执行的命令"),
        cwd: z.string().optional().describe("执行目录（省略则默认沙箱根）"),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async ({ command, cwd, target_id }, extra) => {
      const logRoot = previewRootForLog(target_id);
      const trace = beginTool("job_start", extra, {
        cwd: safeDisplayDir(logRoot, cwd, config.token),
        cmd: summarizeText(command, MAX_CMD_LOG_CHARS, config.token),
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const dir = resolveOptionalDir(resolved.root, cwd);
        const effectiveRoot = resolveAccessRoot(resolved.root, dir, "write");
        const response = await getExecutor().jobStart({
          command,
          root: effectiveRoot,
          cwd: dir,
          maxOutputBytes: config.maxOutputBytes,
          shell: config.shell,
          policy: config.commandPolicy,
          scope: resolved.scope,
        });
        return trace.ok(
          `已启动后台任务 ${response.job_id}（pid ${response.pid}）。用 job_output 查看输出与状态。`,
          { job_id: response.job_id, pid: response.pid },
        );
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "job_output",
    {
      title: "Read job output",
      description: `读取后台任务的增量输出与退出状态（传入 job_id 且省略 wait_ms 时默认等待 ${DEFAULT_JOB_WAIT_MS}ms，已退出任务立刻返回；省略 job_id 则返回当前运行中与近期已完成任务的概览），任务结束后保留结果供反复查看。`,
      annotations: READ_ONLY_ANNOTATIONS,
      inputSchema: strictInputSchema({
        job_id: z
          .string()
          .optional()
          .describe("job_start 或 bash 转后台返回的任务 id（省略则返回当前运行中与近期已完成任务的概览）"),
        offset: z.number().int().min(0).optional().describe("从第几个字节开始读（省略则默认 0）"),
        wait_ms: z
          .number()
          .int()
          .min(0)
          .max(MAX_JOB_WAIT_MS)
          .optional()
          .describe(
            `可选短等待毫秒数（0-${MAX_JOB_WAIT_MS}，传入 job_id 且省略时默认 ${DEFAULT_JOB_WAIT_MS}；显式传 0 立刻返回；任务退出或有新输出时提前返回）`,
          ),
        wait_for_exit: z
          .boolean()
          .optional()
          .describe("为 true 时等待任务退出或 wait_ms 到期才返回，不被中途零碎输出提前唤醒（省略则默认 false）"),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async ({ job_id, offset, wait_ms, wait_for_exit, target_id }, extra) => {
      const trimmedJobId = job_id?.trim();
      if (!trimmedJobId) {
        const trace = beginTool("job_output", extra, {
          mode: "overview",
          target: target_id ?? getSessionTarget(),
        });
        try {
          const resolved = resolveExecutionTarget(target_id);
          const response = await getExecutor().jobOutput({
            maxOutputBytes: config.maxOutputBytes,
            scope: resolved.scope,
          });
          if ("mode" in response) {
            if (response.jobs.length === 0) {
              return trace.ok("当前没有运行中或近期已完成的后台任务。", {
                mode: "overview",
                count: 0,
              });
            }
            const lines = response.jobs.map((item) => {
              let exitDetail = "";
              if (item.status === "exited") {
                if (item.exit_code !== null) {
                  exitDetail = ` (exit=${item.exit_code})`;
                } else if (item.terminated_reason) {
                  exitDetail = ` (${item.terminated_reason})`;
                } else {
                  exitDetail = " (terminated)";
                }
              }
              return `- ${item.job_id} | ${item.status}${exitDetail} | 已运行 ${formatElapsedMs(item.elapsed_ms)} | ${item.total_bytes} 字节 | ${item.command_summary}`;
            });
            const text = `后台任务概览（运行中 ${response.running_count} 个，共 ${response.jobs.length} 条）：\n${lines.join("\n")}`;
            return trace.ok(text, {
              mode: "overview",
              running: response.running_count,
              count: response.jobs.length,
            });
          }
          return trace.fail("执行器返回的后台任务概览格式异常");
        } catch (err) {
          return trace.fail(formatCaughtError(err));
        }
      }

      const effectiveWait = wait_ms ?? DEFAULT_JOB_WAIT_MS;
      const trace = beginTool("job_output", extra, {
        job_id: trimmedJobId,
        offset: offset ?? 0,
        wait_ms: effectiveWait > 0 ? effectiveWait : undefined,
        wait_for_exit: wait_for_exit || undefined,
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const response = await getExecutor().jobOutput({
          jobId: trimmedJobId,
          offset,
          waitMs: effectiveWait,
          waitForExit: wait_for_exit,
          maxOutputBytes: config.maxOutputBytes,
          scope: resolved.scope,
        });
        if ("mode" in response) {
          return trace.fail("执行器返回了任务概览而非单任务输出");
        }
        const head = [`status: ${response.status}`, `job_id: ${response.job_id}`];
        if (response.exit_code !== null) head.push(`exit_code: ${response.exit_code}`);
        if (response.terminated_reason) {
          head.push(`terminated_reason: ${response.terminated_reason}`);
        } else if (response.status === "exited" && response.exit_code === null) {
          head.push("terminated_reason: terminated");
        }
        if (typeof response.elapsed_ms === "number") {
          head.push(`elapsed: ${formatElapsedMs(response.elapsed_ms)}`);
        }
        if (response.status === "exited") {
          head.push(`total_bytes: ${response.total_bytes}`);
        }
        if (response.spill_capped) {
          head.push("spill_capped: 输出已达 10 MB 落盘上限，后续字节已省略");
        }
        let body = response.output;
        if (body === "" && response.status === "running") {
          body =
            effectiveWait === 0
              ? "（暂无新输出；可传 wait_ms 或 wait_for_exit: true 等待任务进展，避免高频空轮询）"
              : "（暂无新输出）";
        } else if (body === "" && response.status === "exited") {
          body = response.total_bytes === 0 ? "（无输出）" : "（已读至输出末尾）";
        }
        let text = `${head.join("\n")}\n\n${body}`;
        const remain = Math.max(0, response.total_bytes - response.next_offset);
        if (response.status === "running" || response.next_offset < response.total_bytes) {
          text += `\n\n[已读 ${response.next_offset} / ${response.total_bytes} 字节，剩余约 ${remain} 字节；下次调用用 offset=${response.next_offset} 继续读取]`;
        }
        const outputBytes = Buffer.byteLength(response.output, "utf8");
        const isEmptyPoll = response.status === "running" && outputBytes === 0;
        return trace.ok(
          text,
          {
            status: response.status,
            bytes: outputBytes,
            exit: response.exit_code ?? undefined,
          },
          isEmptyPoll ? "debug" : "info",
        );
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "job_kill",
    {
      title: "Kill background job",
      description: "终止后台任务连同其派生的进程树，立刻返回回执，随后用 job_output 确认退出。",
      annotations: JOB_KILL_ANNOTATIONS,
      inputSchema: strictInputSchema({
        job_id: z.string().describe("job_start 返回的任务 id"),
        target_id: TARGET_ID_SCHEMA,
      }),
    },
    async ({ job_id, target_id }, extra) => {
      const trace = beginTool("job_kill", extra, {
        job_id,
        target: target_id ?? getSessionTarget(),
      });
      try {
        const resolved = resolveExecutionTarget(target_id);
        const response = await getExecutor().jobKill({ jobId: job_id, scope: resolved.scope });
        const head = [`killed: ${response.killed}`, `status: ${response.status}`, `job_id: ${response.job_id}`];
        if (response.exit_code !== null) {
          head.push(`exit_code: ${response.exit_code}`);
        }
        if (response.terminated_reason) {
          head.push(`terminated_reason: ${response.terminated_reason}`);
        } else if (response.killed) {
          head.push("terminated_reason: killed");
        } else if (response.status === "exited" && response.exit_code === null) {
          head.push("terminated_reason: terminated");
        }
        const detail =
          response.exit_code !== null
            ? `exit_code: ${response.exit_code}`
            : `terminated_reason: ${response.terminated_reason ?? "terminated"}`;
        const note = response.killed
          ? `已终止 ${response.job_id} 的进程树。用 job_output 确认退出状态。`
          : `${response.job_id} 已经结束（${detail}），无需终止。`;
        return trace.ok(`${head.join("\n")}\n\n${note}`, {
          killed: response.killed,
          status: response.status,
        });
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );

  server.registerTool(
    "target_bind",
    {
      title: "Bind session target",
      description:
        "查看、切换或清除当前会话绑定的工作目标；省略参数时返回当前绑定状态与全部可用目标，传 target_id 切换绑定，传 clear: true 清除绑定。",
      annotations: TARGET_BIND_ANNOTATIONS,
      inputSchema: strictInputSchema({
        target_id: z
          .string()
          .optional()
          .describe("要绑定到当前会话的工作目标 ID（省略则查看当前绑定状态与可用目标列表）"),
        clear: z.boolean().optional().describe("为 true 时清除当前会话的工作目标绑定"),
        web_url: z.string().optional().describe("可选：关联到当前会话的网页对话完整链接"),
        web_chat_id: z.string().optional().describe("可选：关联到当前会话的网页对话短 ID"),
        web_title: z.string().optional().describe("可选：当前网页对话的简短标题"),
      }),
    },
    async ({ target_id, clear, web_url, web_chat_id, web_title }, extra) => {
      const trimmedId = target_id?.trim() || undefined;
      const hasWebPatch =
        web_url !== undefined || web_chat_id !== undefined || web_title !== undefined;
      const trace = beginTool("target_bind", extra, {
        target: trimmedId,
        clear: clear || undefined,
        web_meta: hasWebPatch || undefined,
      });
      try {
        const currentShellLabel = configuredShellLabel(config.shell);
        if (clear && trimmedId) {
          return trace.fail("不能同时传入 target_id 与 clear: true");
        }

        const webPatch: WebSessionInput | undefined = hasWebPatch
          ? {
              ...(web_url !== undefined ? { webUrl: web_url } : {}),
              ...(web_chat_id !== undefined ? { webChatId: web_chat_id } : {}),
              ...(web_title !== undefined ? { webTitle: web_title } : {}),
            }
          : undefined;

        if (webPatch) {
          mergeWebSessionMeta(getSessionMeta(), webPatch);
        }

        if (clear) {
          setSessionTarget(null);
          if (webPatch) {
            setSessionMeta(webPatch);
          }
          const fallbackNote = config.requireTargetBinding
            ? "当前服务已开启强制目标绑定（requireTargetBinding），后续执行工具前需重新绑定目标或传 target_id。"
            : `后续将默认使用沙箱根：${config.root}`;
          const webLines = formatWebMetaLines(getSessionMeta());
          const extraWeb = webLines.length > 0 ? `\n${webLines.join("\n")}` : "";
          return trace.ok(
            `已清除当前会话的工作目标绑定。\n${fallbackNote}\n系统：${osLabel}\nShell：${currentShellLabel}${extraWeb}`,
            { action: "clear" },
          );
        }
        if (trimmedId) {
          const configuredTargets = config.targets ?? {};
          const availableIds = Object.keys(configuredTargets);
          const target = Object.prototype.hasOwnProperty.call(configuredTargets, trimmedId)
            ? configuredTargets[trimmedId]
            : undefined;
          if (!target) {
            const availText =
              availableIds.length > 0
                ? `当前可用目标：${availableIds.join("、")}`
                : "当前未配置任何目标（config.targets 为空）";
            return trace.fail(`工作目标 "${trimmedId}" 不存在。${availText}`);
          }
          setSessionTarget(target.id);
          if (webPatch) {
            setSessionMeta(webPatch);
          }
          const labelPart = target.label ? `（${target.label}）` : "";
          const webLines = formatWebMetaLines(getSessionMeta());
          const extraWeb = webLines.length > 0 ? `\n${webLines.join("\n")}` : "";
          return trace.ok(
            `已将当前会话绑定到工作目标：${target.id}${labelPart}\n路径：${target.path}\n节点：${target.nodeId}\n系统：${osLabel}\nShell：${currentShellLabel}${extraWeb}`,
            { action: "bind", target_id: target.id },
          );
        }

        if (webPatch) {
          setSessionMeta(webPatch);
        }

        const currentId = getSessionTarget()?.trim() || undefined;
        const configuredTargets = config.targets ?? {};
        const currentTarget =
          currentId && Object.prototype.hasOwnProperty.call(configuredTargets, currentId)
            ? configuredTargets[currentId]
            : undefined;
        let statusLines: string[];
        if (currentTarget) {
          const labelPart = currentTarget.label ? `（${currentTarget.label}）` : "";
          statusLines = [
            `当前绑定目标：${currentTarget.id}${labelPart}`,
            `路径：${currentTarget.path}`,
            `节点：${currentTarget.nodeId}`,
            `系统：${osLabel}`,
            `Shell：${currentShellLabel}`,
          ];
        } else if (currentId) {
          statusLines = [
            `当前绑定目标：${currentId}（已失效，不在当前 config.targets 中；请重新绑定或传 clear: true 清除）`,
            `系统：${osLabel}`,
            `Shell：${currentShellLabel}`,
          ];
        } else {
          const modeNote = config.requireTargetBinding
            ? "未绑定（已开启 requireTargetBinding，执行工具前需先绑定目标）"
            : "未绑定（默认使用沙箱根）";
          statusLines = [
            `当前绑定目标：${modeNote}`,
            `路径：${config.root}`,
            `系统：${osLabel}`,
            `Shell：${currentShellLabel}`,
          ];
        }
        const webLines = formatWebMetaLines(getSessionMeta());
        if (webLines.length > 0) {
          statusLines.push(...webLines);
        }
        const identity = getRuntimeIdentity();
        statusLines.push(
          `服务版本：v${identity.version} · 指纹：${identity.buildId} · 启动：${identity.startedAt}`,
        );
        return trace.ok(`${statusLines.join("\n")}\n\n${formatTargetsList()}`, {
          action: webPatch ? "meta" : "status",
          target_id: currentId,
        });
      } catch (err) {
        return trace.fail(formatCaughtError(err));
      }
    },
  );
}
