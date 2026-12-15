import { z } from "zod";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { getExecutor } from "../executor.js";
import { summarizeText } from "../log.js";
import { resolveOptionalDir } from "../sandboxPath.js";
import {
  DEFAULT_JOB_WAIT_MS,
  DEFAULT_SEARCH_LIMIT,
  EXEC_ANNOTATIONS,
  MAX_BASH_TIMEOUT_MS,
  MAX_CMD_LOG_CHARS,
  MAX_GREP_CONTEXT,
  MAX_PATTERN_LOG_CHARS,
  MAX_SEARCH_LIMIT,
  MIN_BASH_TIMEOUT_MS,
  READ_ONLY_ANNOTATIONS,
  REGEX_META_RE,
  TARGET_ID_SCHEMA,
  formatCaughtError,
  formatElapsedMs,
  safeDisplayDir,
  strictInputSchema,
  type ToolsRuntime,
} from "./context.js";

export function registerGroup(server: McpServer, rt: ToolsRuntime): void {
  const {
    config,
    envSuffix,
    defaultTimeoutSec,
    getSessionTarget,
    resolveAccessRoot,
    resolveExecutionTarget,
    previewRootForLog,
    beginTool,
  } = rt;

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
}
