import path from "node:path";
import { z } from "zod";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { getExecutor } from "../executor.js";
import { MEDIA_LINK_TTL_SECONDS } from "../mediaLinks.js";
import { displayPath, resolveRequiredFileTarget } from "../sandboxPath.js";
import {
  DEFAULT_READ_DIR_LIMIT,
  DEFAULT_READ_FILE_LIMIT,
  EDIT_ANNOTATIONS,
  MAX_READ_LIMIT,
  READ_ONLY_ANNOTATIONS,
  TARGET_ID_SCHEMA,
  WRITE_ANNOTATIONS,
  formatBinaryBytes,
  formatCaughtError,
  safeDisplayFile,
  strictInputSchema,
  type ToolsRuntime,
} from "./context.js";

export function registerGroup(server: McpServer, rt: ToolsRuntime): void {
  const {
    config,
    options,
    envSuffix,
    getSessionTarget,
    resolveAccessRoot,
    resolveExecutionTarget,
    previewRootForLog,
    beginTool,
  } = rt;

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
}
