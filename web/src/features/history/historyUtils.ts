import type { TargetItem } from "../../lib/api";
import {
  DEFAULT_WORKSPACE_ID,
  type LogicalSession,
  type SessionLifecycleStatus,
} from "../workspace/workspaceTypes";
import { formatPath, projectDisplayName } from "../workspace/workspaceUtils";

export type TimeBucketKey = "today" | "yesterday" | "week" | "older";

export interface TimeBucketGroup<T> {
  key: TimeBucketKey;
  label: string;
  items: T[];
}

export function groupByTimeBucket<T>(
  items: T[],
  getTimestampMs: (item: T) => number
): TimeBucketGroup<T>[] {
  const now = new Date();
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const startOfYesterday = startOfToday - 24 * 3600 * 1000;
  const startOfWeek = startOfToday - 6 * 24 * 3600 * 1000;

  const buckets: Record<TimeBucketKey, T[]> = {
    today: [],
    yesterday: [],
    week: [],
    older: [],
  };

  for (const item of items) {
    const ts = getTimestampMs(item);
    if (ts >= startOfToday) buckets.today.push(item);
    else if (ts >= startOfYesterday) buckets.yesterday.push(item);
    else if (ts >= startOfWeek) buckets.week.push(item);
    else buckets.older.push(item);
  }

  const defs: Array<{ key: TimeBucketKey; label: string }> = [
    { key: "today", label: "今天" },
    { key: "yesterday", label: "昨天" },
    { key: "week", label: "近 7 天" },
    { key: "older", label: "更早" },
  ];

  return defs
    .filter((d) => buckets[d.key].length > 0)
    .map((d) => ({ key: d.key, label: d.label, items: buckets[d.key] }));
}

export function formatDateTimeShort(ms?: number | null): string {
  if (!ms || ms <= 0) return "--";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "--";
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  const hhmm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  const sameYear = d.getFullYear() === now.getFullYear();
  const sameDay =
    sameYear && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
  if (sameDay) return `今天 ${hhmm}`;
  const md = `${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
  return sameYear ? `${md} ${hhmm}` : `${d.getFullYear()}-${md} ${hhmm}`;
}

export function formatSpanDuration(ms: number): string {
  const safe = Math.max(0, Math.floor(ms));
  if (safe < 1000) return `${safe}ms`;
  const sec = Math.floor(safe / 1000);
  if (sec < 60) return `${sec}s`;
  const min = Math.floor(sec / 60);
  const remSec = sec % 60;
  if (min < 60) return remSec > 0 ? `${min}m ${remSec}s` : `${min}m`;
  const hr = Math.floor(min / 60);
  const remMin = min % 60;
  return remMin > 0 ? `${hr}h ${remMin}m` : `${hr}h`;
}

export function lifecycleBadgeMeta(status: SessionLifecycleStatus): {
  label: string;
  cls: string;
} {
  switch (status) {
    case "active":
      return { label: "运行中", cls: "is-active" };
    case "archived":
      return { label: "已归档", cls: "is-archived" };
    case "dormant":
      return { label: "休眠", cls: "is-dormant" };
    case "ended":
    default:
      return { label: "已结束", cls: "is-ended" };
  }
}

export function isHistoricalWorkspace(
  targetId: string | null | undefined,
  targetMap: Map<string, TargetItem>
): boolean {
  return Boolean(targetId && targetId !== DEFAULT_WORKSPACE_ID && !targetMap.has(targetId));
}

export function resolveWorkspaceLabel(
  targetId: string | null | undefined,
  targetMap: Map<string, TargetItem>
): string {
  if (!targetId || targetId === DEFAULT_WORKSPACE_ID) return "默认工作区";
  const proj = targetMap.get(targetId);
  return proj ? projectDisplayName(proj) : `历史项目 · ${targetId}`;
}

export function collectWorkspaceFilterOptions(
  sessions: LogicalSession[],
  targets: TargetItem[],
  targetMap: Map<string, TargetItem>
): Array<{ value: string; label: string; hint?: string }> {
  const opts: Array<{ value: string; label: string; hint?: string }> = [
    { value: "all", label: "全部工作区" },
    { value: DEFAULT_WORKSPACE_ID, label: "默认工作区" },
  ];
  const seen = new Set<string>(["all", DEFAULT_WORKSPACE_ID]);

  for (const t of targets) {
    if (seen.has(t.id)) continue;
    seen.add(t.id);
    opts.push({ value: t.id, label: projectDisplayName(t), hint: formatPath(t.path) });
  }
  for (const s of sessions) {
    if (s.targetId && !seen.has(s.targetId)) {
      seen.add(s.targetId);
      const known = targetMap.get(s.targetId);
      opts.push({
        value: s.targetId,
        label: known ? projectDisplayName(known) : `历史项目 · ${s.targetId}`,
        hint: known ? formatPath(known.path) : "已从当前配置移除",
      });
    }
  }
  return opts;
}

export interface ExtractedShellCommand {
  command: string;
  cwd?: string;
  timeoutMs?: number;
  targetId?: string;
}

function decodePartialJsonString(src: string, startIdx: number): string {
  let out = "";
  let i = startIdx;
  const len = src.length;

  while (i < len) {
    const ch = src[i];
    if (ch === "\\") {
      if (i + 1 >= len) break;
      const next = src[i + 1];
      if (next === "n") out += "\n";
      else if (next === "r") out += "\r";
      else if (next === "t") out += "\t";
      else if (next === '"' || next === "\\" || next === "/") out += next;
      else if (next === "u" && i + 5 < len) {
        const hex = src.slice(i + 2, i + 6);
        if (/^[0-9a-fA-F]{4}$/.test(hex)) {
          out += String.fromCharCode(parseInt(hex, 16));
          i += 6;
          continue;
        }
        out += "\\u";
      } else {
        out += next;
      }
      i += 2;
      continue;
    }
    if (ch === '"') {
      const rest = src.slice(i + 1).trimStart();
      if (rest.length === 0 || rest.startsWith(",") || rest.startsWith("}")) {
        break;
      }
      out += '"';
      i += 1;
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

export function extractShellCommand(
  tool: string,
  argsJson: string
): ExtractedShellCommand | null {
  const isShellTool =
    tool === "bash" ||
    tool === "job_start" ||
    tool.endsWith("__bash") ||
    tool.endsWith("__job_start");
  if (!isShellTool) return null;

  const raw = typeof argsJson === "string" ? argsJson : "";
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      const obj = parsed as Record<string, unknown>;
      const cmdVal = typeof obj.command === "string" ? obj.command : obj.cmd;
      if (typeof cmdVal === "string") {
        const rawTimeout = obj.timeout_ms ?? obj.timeoutMs;
        const rawTarget = obj.target_id ?? obj.targetId;
        return {
          command: cmdVal,
          cwd: typeof obj.cwd === "string" && obj.cwd ? formatPath(obj.cwd) : undefined,
          timeoutMs: typeof rawTimeout === "number" ? rawTimeout : undefined,
          targetId: typeof rawTarget === "string" && rawTarget ? rawTarget : undefined,
        };
      }
    }
  } catch {
    // JSON 被长参数截断或中间省略时走结构化流式回退解析
  }

  const cwdMatch = /"cwd"\s*:\s*"((?:\\.|[^"\\])*)"/.exec(raw);
  const timeoutMatch = /"timeout_?ms"\s*:\s*(\d+)/i.exec(raw);
  const targetMatch = /"target_?id"\s*:\s*"((?:\\.|[^"\\])*)"/i.exec(raw);
  const meta: Omit<ExtractedShellCommand, "command"> = {
    cwd: cwdMatch?.[1] ? formatPath(cwdMatch[1].replace(/\\\\/g, "/")) : undefined,
    timeoutMs: timeoutMatch?.[1] ? Number(timeoutMatch[1]) : undefined,
    targetId: targetMatch?.[1] || undefined,
  };

  const keyMatch = /"(?:command|cmd)"\s*:\s*"/.exec(raw);
  if (keyMatch) {
    const startIdx = keyMatch.index + keyMatch[0].length;
    const decoded = decodePartialJsonString(raw, startIdx).trim();
    if (decoded) {
      return { command: decoded, ...meta };
    }
  }

  const trimmed = raw.trim();
  if (!trimmed) return { command: "" };
  const strippedPrefix = trimmed
    .replace(/^\{\s*"?(?:command|cmd)"?\s*:\s*"?/i, "")
    .replace(/"?\s*\}$/, "")
    .trim();
  return { command: strippedPrefix || trimmed, ...meta };
}

export const extractShellCallFromArgs = extractShellCommand;

export function prettyFormatJsonArgs(raw: string): string {
  if (!raw) return "{}";
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return raw;
  }
}
