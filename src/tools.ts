import { z } from "zod";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import type { AppConfig } from "./config.js";
import { getExecutor, resolveShell } from "./executor.js";
import { logDebug, logEvent, logWarn, summarizeText } from "./log.js";
import type { LogFieldValue, LogLevel } from "./log.js";
import {
  displayPath,
  resolveOptionalDir,
  resolveRequiredFileTarget,
} from "./sandboxPath.js";
import type {
  BashResponse,
  EditResponse,
  GlobResponse,
  GrepResponse,
  JobKillResponse,
  JobOutputResponse,
  JobStartResponse,
  ReadResponse,
  WriteResponse,
} from "./executor.js";

/** glob/grep 单次返回条数上限；工具 schema 没有 limit 参数，上限在协议层固定 */
const MAX_SEARCH_RESULTS = 100;
/**
 * grep 的协议超时：rg 不在 PATH 时执行器会现场下载 pinned 版本（分钟级），
 * 搜索本身毫秒级，预算全部留给下载兜底。
 */
const GREP_TIMEOUT_MS = 300_000;
/** glob/grep 的 pattern 日志截断上限 */
const MAX_PATTERN_LOG_CHARS = 80;
/** bash/job_start 的命令日志截断上限 */
const MAX_CMD_LOG_CHARS = 120;
/** 错误原因摘要截断上限 */
const MAX_ERR_LOG_CHARS = 160;
/** 标准 MCP 只读工具注解，帮助云端连接器识别无副作用查询 */
const READ_ONLY_ANNOTATIONS = {
  readOnlyHint: true,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: false,
} as const;

export interface RegisterToolsOptions {
  /** HTTP 传输下返回当前会话 id；stdio 下省略，日志记为 stdio */
  sessionId?: () => string | undefined;
  /** 对外公网地址（隧道地址优先），用于拼 serverInfo.icons 的可访问 URL */
  baseUrl?: string;
}

/**
 * 面板「可用工具」卡用的短说明。名称必须与下面 registerTools 注册的一一对应，
 * tests/panel.test.ts 会拿它跟 MCP 客户端列出来的清单比对，防止两处漂移。
 */
export const TOOL_SUMMARY: ReadonlyArray<{ name: string; summary: string }> = [
  { name: "read", summary: "读文件或列目录，支持分页" },
  { name: "write", summary: "覆盖写文件，自动建父目录" },
  { name: "edit", summary: "按上下文替换文件片段" },
  { name: "bash", summary: "在沙箱里跑命令" },
  { name: "glob", summary: "按通配符找文件" },
  { name: "grep", summary: "按正则搜内容" },
  { name: "job_start", summary: "起后台长任务" },
  { name: "job_output", summary: "读后台任务输出" },
  { name: "job_kill", summary: "结束后台任务" },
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

/** 仅凭配置安全推断展示用 Shell 名称，不探测磁盘以免缺 Git Bash 时阻断非 shell 工具注册 */
function configuredShellLabel(shell: AppConfig["shell"]): "git-bash" | "pwsh" {
  return shell === "pwsh" ? "pwsh" : "git-bash";
}

function formatElapsedMs(ms: number): string {
  return ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;
}

/** 全部 9 个工具统一启用严格对象校验：导出 additionalProperties: false，并在传错键名时直接回显未知键名（不回显值） */
function strictInputSchema<T extends z.ZodRawShape>(shape: T) {
  return z.object(shape).strict();
}

export function registerTools(
  server: McpServer,
  config: AppConfig,
  options?: RegisterToolsOptions,
): void {
  const shellLabel = configuredShellLabel(config.shell);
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
      description:
        "读取文本文件（带行号）或列出目录直属子项（目录优先带 /）。用 offset/limit 分页，列根目录传 \".\"。",
      annotations: READ_ONLY_ANNOTATIONS,
      inputSchema: strictInputSchema({
        path: z.string().describe("文件或目录路径，绝对路径或相对根目录（列根目录传 \".\"）"),
        offset: z
          .number()
          .int()
          .refine((n) => n !== 0, "offset 不能为 0")
          .optional()
          .describe("起始行号或目录项序号（正数从 1 开始；仅文件支持负数从末尾倒数，如 -50）"),
        limit: z
          .number()
          .int()
          .min(1)
          .max(2000)
          .optional()
          .describe("最多读取多少行或目录项（文件默认 2000，目录默认 200，上限 2000）"),
      }),
    },
    async ({ path: filePath, offset, limit }, extra) => {
      const trace = beginTool("read", extra, {
        path: safeDisplayFile(config.root, filePath, config.token),
        offset,
        limit,
      });
      try {
        const target = resolveRequiredFileTarget(config.root, filePath);
        const payload: Record<string, unknown> = {
          op: "read",
          ...target,
          max_output_bytes: config.maxOutputBytes,
        };
        if (offset !== undefined) payload.offset = offset;
        if (limit !== undefined) payload.limit = limit;
        const response = await getExecutor().request<ReadResponse>(payload);
        if (!response.ok) return trace.fail(response.error);
        const relPath = displayPath(config.root, target.path);
        if (response.kind === "directory") {
          const reqOffset = offset ?? 1;
          if (response.total_entries === 0) {
            return trace.ok(`[目录 ${relPath} | 共 0 项（空目录）]`, { entries: "0/0" });
          }
          if (response.end_entry === 0) {
            return trace.ok(
              `[目录 ${relPath} | 共 ${response.total_entries} 项，offset=${reqOffset} 超出末尾]`,
              { entries: `0/${response.total_entries}` },
            );
          }
          const base = `第 ${response.start_entry}-${response.end_entry} 项，共 ${response.total_entries} 项`;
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
        if (response.total_lines === 0) {
          const emptyHeader =
            offset !== undefined && offset > 1
              ? `[文件 ${relPath} | 共 0 行（空文件，请求 offset=${offset} 超出末尾）]`
              : `[文件 ${relPath} | 共 0 行（空文件）]`;
          return trace.ok(emptyHeader, { lines: "0/0" });
        }
        const base = `第 ${response.start_line}-${response.end_line} 行，共 ${response.total_lines} 行`;
        const notes: string[] = [];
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
            ? `[文件 ${relPath} | ${base}；${notes.join("；")}]`
            : `[文件 ${relPath} | ${base}]`;
        const text = response.content ? `${header}\n${response.content}` : header;
        return trace.ok(text, {
          lines: `${response.start_line}-${response.end_line}/${response.total_lines}`,
        });
      } catch (err) {
        return trace.fail((err as Error).message);
      }
    },
  );

  server.registerTool(
    "write",
    {
      title: "Write file",
      description: "把内容整体写入文件，覆盖原文件（沙箱内缺失的父目录会自动创建）。需要局部修改请用 edit。",
      inputSchema: strictInputSchema({
        path: z.string().describe("文件路径，绝对路径或相对根目录"),
        content: z.string().describe("完整文件内容"),
      }),
    },
    async ({ path: filePath, content }, extra) => {
      const trace = beginTool("write", extra, {
        path: safeDisplayFile(config.root, filePath, config.token),
        bytes: Buffer.byteLength(content, "utf8"),
      });
      try {
        const target = resolveRequiredFileTarget(config.root, filePath);
        const response = await getExecutor().request<WriteResponse>({
          op: "write",
          ...target,
          content,
        });
        if (!response.ok) return trace.fail(response.error);
        const action = response.created ? "已新建" : "已覆盖";
        return trace.ok(
          `${action} ${displayPath(config.root, target.path)}（${response.bytes_written} 字节）`,
          { bytes: response.bytes_written, created: response.created },
        );
      } catch (err) {
        return trace.fail((err as Error).message);
      }
    },
  );

  server.registerTool(
    "edit",
    {
      title: "Edit file",
      description:
        "在文件中把 old_string 替换成 new_string。old_string 必须在文件里唯一出现，否则失败。这是修改代码的默认方式。",
      inputSchema: strictInputSchema({
        path: z.string().describe("文件路径"),
        old_string: z.string().describe("要被替换的原文，必须唯一"),
        new_string: z.string().describe("替换后的内容"),
        replace_all: z.boolean().optional().describe("为 true 时替换所有匹配"),
      }),
    },
    async ({ path: filePath, old_string, new_string, replace_all }, extra) => {
      const trace = beginTool("edit", extra, {
        path: safeDisplayFile(config.root, filePath, config.token),
        old_len: old_string.length,
        new_len: new_string.length,
      });
      try {
        const target = resolveRequiredFileTarget(config.root, filePath);
        const response = await getExecutor().request<EditResponse>({
          op: "edit",
          ...target,
          old_string,
          new_string,
          replace_all: replace_all ?? false,
        });
        if (!response.ok) return trace.fail(response.error);
        const where =
          response.start_line === response.end_line
            ? `第 ${response.start_line} 行`
            : `第 ${response.start_line}-${response.end_line} 行`;
        const detail =
          response.replacements === 1
            ? where
            : `替换 ${response.replacements} 处，首处${where}`;
        return trace.ok(`已编辑 ${displayPath(config.root, target.path)}（${detail}）`, {
          replacements: response.replacements,
          lines: `${response.start_line}-${response.end_line}`,
        });
      } catch (err) {
        return trace.fail((err as Error).message);
      }
    },
  );

  server.registerTool(
    "bash",
    {
      title: "Run command",
      description: `在工作目录执行命令（当前 Shell：${shellLabel}）并返回输出与退出码。默认 45 秒超时自动转入后台任务并返回 job_id（传 kill_on_timeout: true 可改为超时直接终止）；长任务也可直接用 job_start。`,
      inputSchema: strictInputSchema({
        command: z.string().describe("要执行的命令"),
        cwd: z.string().optional().describe("工作目录，默认根目录"),
        timeout_ms: z.number().int().min(1000).max(600_000).optional().describe("超时毫秒（默认 45000）"),
        kill_on_timeout: z
          .boolean()
          .optional()
          .describe("为 true 时超时立即终止进程树，默认 false（超时自动转入后台任务）"),
      }),
    },
    async ({ command, cwd, timeout_ms, kill_on_timeout }, extra) => {
      const trace = beginTool("bash", extra, {
        cwd: safeDisplayDir(config.root, cwd, config.token),
        cmd: summarizeText(command, MAX_CMD_LOG_CHARS, config.token),
      });
      try {
        const dir = resolveOptionalDir(config.root, cwd);
        const timeout = timeout_ms ?? config.defaultTimeoutMs;
        const response = await getExecutor().request<BashResponse>({
          op: "bash",
          command,
          root: config.root,
          cwd: dir,
          timeout_ms: timeout,
          max_output_bytes: config.maxOutputBytes,
          kill_on_timeout: kill_on_timeout ?? false,
          shell: resolveShell(config),
          policy: config.commandPolicy,
        });
        if (!response.ok) return trace.fail(response.error);
        const body = response.output ? `\n\n${response.output}` : "";
        if ("promoted_to_job" in response && response.promoted_to_job) {
          const head = [
            `status: ${response.status}`,
            "promoted_to_job: true",
            `job_id: ${response.job_id}`,
          ];
          if (typeof response.elapsed_ms === "number") {
            head.push(`elapsed: ${formatElapsedMs(response.elapsed_ms)}`);
          }
          head.push(
            `note: 命令超过 ${timeout}ms 已自动转入后台任务继续运行；用 job_output(job_id="${response.job_id}", offset=0) 查看输出，或用 job_kill(job_id="${response.job_id}") 终止`,
          );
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
          head.push(`job_id: ${response.job_id}`);
          head.push(
            `truncated: 总计 ${totalBytes} 字节，下方仅展示头尾预览；用 job_output(job_id="${response.job_id}", offset=0) 分段读取完整输出`,
          );
          if (response.spill_capped) {
            head.push("spill_capped: 输出已达 10 MB 落盘上限，后续字节已省略");
          }
        }
        return trace.ok(`${head.join("\n")}${body}`, {
          exit: response.exit_code ?? undefined,
          job_id: response.job_id,
        });
      } catch (err) {
        return trace.fail((err as Error).message);
      }
    },
  );

  server.registerTool(
    "glob",
    {
      title: "Find files",
      description:
        "按通配符查找文件路径，遵循 .gitignore（默认包含隐藏文件，传 hidden: false 可排除；.git 始终排除），返回按修改时间倒序的列表。",
      annotations: READ_ONLY_ANNOTATIONS,
      inputSchema: strictInputSchema({
        pattern: z.string().describe("通配符，例如 **/*.ts"),
        path: z.string().optional().describe("搜索起点，默认根目录"),
        hidden: z
          .boolean()
          .optional()
          .describe("是否包含隐藏文件与隐藏目录（默认 true，.git 始终排除）"),
      }),
    },
    async ({ pattern, path: searchPath, hidden }, extra) => {
      const trace = beginTool("glob", extra, {
        path: safeDisplayDir(config.root, searchPath, config.token),
        pattern: summarizeText(pattern, MAX_PATTERN_LOG_CHARS, config.token),
      });
      try {
        const dir = resolveOptionalDir(config.root, searchPath);
        const response = await getExecutor().request<GlobResponse>({
          op: "glob",
          root: config.root,
          path: dir,
          pattern,
          hidden: hidden ?? true,
          max_results: MAX_SEARCH_RESULTS,
        });
        if (!response.ok) return trace.fail(response.error);
        if (response.paths.length === 0) {
          return trace.ok(`没有匹配「${pattern}」的文件（已遵守 .gitignore）。`, { matches: 0 });
        }
        let text = response.paths.join("\n");
        if (response.truncated) {
          text += `\n\n共 ${response.total_matches} 个匹配，按修改时间从新到旧显示前 ${response.paths.length} 个，还有更多未显示；用更具体的 pattern 或指定 path 缩小搜索范围。`;
        } else {
          text += `\n\n共 ${response.total_matches} 个匹配。`;
        }
        return trace.ok(text, {
          matches: response.total_matches,
          truncated: response.truncated ? true : undefined,
        });
      } catch (err) {
        return trace.fail((err as Error).message);
      }
    },
  );

  server.registerTool(
    "grep",
    {
      title: "Search content",
      description: "在文件内容里搜索正则或字面量，按文件分组返回匹配行与行号。底层调用 ripgrep。",
      annotations: READ_ONLY_ANNOTATIONS,
      inputSchema: strictInputSchema({
        pattern: z.string().describe("正则表达式（传 literal: true 时按字面量匹配）"),
        path: z.string().optional().describe("搜索起点（目录或单文件），默认根目录"),
        glob: z.string().optional().describe("限定文件范围，例如 *.ts"),
        ignore_case: z.boolean().optional().describe("是否忽略大小写"),
        literal: z.boolean().optional().describe("为 true 时按字面量搜索（不解析正则元字符）"),
        context: z
          .number()
          .int()
          .min(0)
          .max(10)
          .optional()
          .describe("可选上下文行数（0-10，默认 0；上下文行用 line- 格式展示）"),
      }),
    },
    async ({ pattern, path: searchPath, glob, ignore_case, literal, context }, extra) => {
      const trace = beginTool("grep", extra, {
        path: safeDisplayDir(config.root, searchPath, config.token),
        pattern: summarizeText(pattern, MAX_PATTERN_LOG_CHARS, config.token),
        glob: glob ? summarizeText(glob, 40, config.token) : undefined,
        context: context && context > 0 ? context : undefined,
      });
      try {
        const dir = resolveOptionalDir(config.root, searchPath);
        const response = await getExecutor().request<GrepResponse>({
          op: "grep",
          root: config.root,
          path: dir,
          pattern,
          glob,
          ignore_case: ignore_case ?? false,
          literal: literal ?? false,
          context: context ?? 0,
          max_results: MAX_SEARCH_RESULTS,
          timeout_ms: GREP_TIMEOUT_MS,
        });
        if (!response.ok) return trace.fail(response.error);
        if (response.matches.length === 0) {
          return trace.ok(
            `没有匹配「${pattern}」的内容（已遵守 .gitignore；可尝试 ignore_case 或放宽 pattern）。`,
            { matches: 0 },
          );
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
              ? ` (${m.line_matches! >= 100 ? "100+" : m.line_matches} matches, showing the first)`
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
        }
        return trace.ok(body, {
          matches: matchCount,
          truncated: response.truncated ? true : undefined,
        });
      } catch (err) {
        return trace.fail((err as Error).message);
      }
    },
  );

  server.registerTool(
    "job_start",
    {
      title: "Start background job",
      description: `在后台启动长任务（当前 Shell：${shellLabel}；构建、测试、监听），立刻返回 job_id。用 job_output 查看进度。`,
      inputSchema: strictInputSchema({
        command: z.string().describe("要执行的命令"),
        cwd: z.string().optional().describe("工作目录，默认根目录"),
      }),
    },
    async ({ command, cwd }, extra) => {
      const trace = beginTool("job_start", extra, {
        cwd: safeDisplayDir(config.root, cwd, config.token),
        cmd: summarizeText(command, MAX_CMD_LOG_CHARS, config.token),
      });
      try {
        const dir = resolveOptionalDir(config.root, cwd);
        const response = await getExecutor().request<JobStartResponse>({
          op: "job_start",
          command,
          root: config.root,
          cwd: dir,
          max_output_bytes: config.maxOutputBytes,
          shell: resolveShell(config),
          policy: config.commandPolicy,
        });
        if (!response.ok) return trace.fail(response.error);
        return trace.ok(
          `已启动后台任务 ${response.job_id}（pid ${response.pid}）。用 job_output 查看输出与状态。`,
          { job_id: response.job_id, pid: response.pid },
        );
      } catch (err) {
        return trace.fail((err as Error).message);
      }
    },
  );

  server.registerTool(
    "job_output",
    {
      title: "Read job output",
      description:
        "读取后台任务的增量输出与退出状态。任务结束后保留结果供反复查看；传 wait_ms 可短等待任务退出或新输出。",
      annotations: READ_ONLY_ANNOTATIONS,
      inputSchema: strictInputSchema({
        job_id: z.string().describe("job_start 返回的 id"),
        offset: z.number().int().min(0).optional().describe("从第几个字节开始读"),
        wait_ms: z
          .number()
          .int()
          .min(0)
          .max(30_000)
          .optional()
          .describe("可选短等待毫秒数（0-30000，默认 0 立即返回；任务退出或有新输出时提前返回）"),
        wait_for_exit: z
          .boolean()
          .optional()
          .describe("为 true 时等待任务退出或 wait_ms 到期才返回，不被中途零碎输出提前唤醒（默认 false）"),
      }),
    },
    async ({ job_id, offset, wait_ms, wait_for_exit }, extra) => {
      const effectiveWait = wait_ms ?? 0;
      const trace = beginTool("job_output", extra, {
        job_id,
        offset: offset ?? 0,
        wait_ms: effectiveWait > 0 ? effectiveWait : undefined,
        wait_for_exit: wait_for_exit || undefined,
      });
      try {
        const response = await getExecutor().request<JobOutputResponse>(
          {
            op: "job_output",
            job_id,
            offset: offset ?? 0,
            wait_ms: effectiveWait,
            wait_for_exit: wait_for_exit ?? false,
            max_output_bytes: config.maxOutputBytes,
          },
          { deadlineMs: Math.max(120_000, effectiveWait + 15_000) },
        );
        if (!response.ok) return trace.fail(response.error);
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
        if (response.spill_capped) {
          head.push("spill_capped: 输出已达 10 MB 落盘上限，后续字节已省略");
        }
        let body = response.output;
        if (body === "" && response.status === "running") body = "（暂无新输出）";
        let text = `${head.join("\n")}\n\n${body}`;
        if (response.status === "running" || response.next_offset < response.total_bytes) {
          text += `\n\n[下次调用用 offset=${response.next_offset} 继续读取]`;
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
        return trace.fail((err as Error).message);
      }
    },
  );

  server.registerTool(
    "job_kill",
    {
      title: "Kill background job",
      description:
        "终止后台任务（连同它派生的子进程），立刻返回回执，用 job_output 确认退出。",
      inputSchema: strictInputSchema({
        job_id: z.string().describe("job_start 返回的 id"),
      }),
    },
    async ({ job_id }, extra) => {
      const trace = beginTool("job_kill", extra, { job_id });
      try {
        const response = await getExecutor().request<JobKillResponse>({
          op: "job_kill",
          job_id,
        });
        if (!response.ok) return trace.fail(response.error);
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
        return trace.fail((err as Error).message);
      }
    },
  );
}
