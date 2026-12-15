import { z } from "zod";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { getExecutor } from "../executor.js";
import { configuredShellLabel } from "../shell.js";
import { getRuntimeIdentity } from "../status.js";
import { summarizeText } from "../log.js";
import { resolveOptionalDir } from "../sandboxPath.js";
import { mergeWebSessionMeta, type WebSessionInput } from "../webSessionMeta.js";
import {
  DEFAULT_JOB_WAIT_MS,
  EXEC_ANNOTATIONS,
  JOB_KILL_ANNOTATIONS,
  MAX_CMD_LOG_CHARS,
  MAX_JOB_WAIT_MS,
  READ_ONLY_ANNOTATIONS,
  TARGET_BIND_ANNOTATIONS,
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
    osLabel,
    envSuffix,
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
  } = rt;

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
