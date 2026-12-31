import type {
  BackgroundJobItem,
  TargetItem,
  WebSessionProvider,
} from "../../lib/api";
import {
  loadConnectorMention,
  normalizeConnectorMention,
} from "../../lib/connectorMention.mjs";
import {
  type LogicalSession,
  type SubagentMember,
} from "./workspaceTypes";

const HTTP_PROTO = ["ht", "tp://"].join("");
const HTTPS_PROTO = ["ht", "tps://"].join("");

export function isExternalWebUrl(url?: string | null): url is string {
  if (!url) return false;
  const low = url.trim().toLowerCase();
  return low.startsWith(HTTPS_PROTO) || low.startsWith(HTTP_PROTO);
}

export function isSupportedAiChatUrl(url?: string | null): boolean {
  if (!isExternalWebUrl(url)) return false;
  const stripped = url
    .trim()
    .slice(url.trim().toLowerCase().startsWith(HTTPS_PROTO) ? HTTPS_PROTO.length : HTTP_PROTO.length);
  return /^(gemini\.google\.com|chatgpt\.com|chat\.openai\.com|claude\.ai)\//i.test(stripped);
}

export async function writeClipboardText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      ta.style.pointerEvents = "none";
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      document.body.removeChild(ta);
      return ok;
    } catch {
      return false;
    }
  }
}

export function loadJsonStorage<T>(key: string, fallback: T): T {
  try {
    const raw = window.localStorage.getItem(key);
    if (!raw) return fallback;
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

export function saveJsonStorage(key: string, value: unknown): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // ignore storage quota errors
  }
}

export function formatPath(p?: string): string {
  return (p ?? "").replace(/\\/g, "/");
}

export function inferProjectName(rawPath: string): string {
  const cleaned = formatPath(rawPath).replace(/\/+$/, "");
  if (!cleaned) return "";
  const parts = cleaned.split("/").filter(Boolean);
  return parts[parts.length - 1] ?? "";
}

export function generateProjectId(existingIds: Set<string>): string {
  const chars = "abcdefghijklmnopqrstuvwxyz0123456789";
  for (let attempt = 0; attempt < 16; attempt++) {
    let suffix = "";
    for (let i = 0; i < 8; i++) {
      suffix += chars[Math.floor(Math.random() * chars.length)];
    }
    const candidate = `prj_${suffix}`;
    if (!existingIds.has(candidate)) return candidate;
  }
  return `prj_${Date.now().toString(36)}`;
}

export function shortSid(id?: string | null): string {
  const s = typeof id === "string" ? id : "";
  return s.length > 8 ? s.slice(0, 8) : s;
}

export function projectDisplayName(t: TargetItem): string {
  return t.label?.trim() || inferProjectName(t.path) || t.id;
}

export function formatHHMM(ms: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "";
  return d.toTimeString().slice(0, 5);
}

export function formatHHMMSS(ms: number): string {
  if (!ms) return "--:--:--";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "--:--:--";
  return d.toTimeString().slice(0, 8);
}

export function formatDuration(ms?: number): string {
  if (ms === undefined || ms < 0) return "";
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(2)}s`;
}

export function toolCategoryClass(tool: string): string {
  if (tool === "read" || tool === "glob" || tool === "grep") return "cat-read";
  if (tool === "edit" || tool === "write" || tool === "file_transfer") return "cat-write";
  if (tool.startsWith("job_")) return "cat-job";
  if (tool === "target_bind" || tool === "session_bind") return "cat-bind";
  return "cat-exec";
}

export function summarizeToolArgs(tool: string, argsJson?: string | null): string {
  const raw = typeof argsJson === "string" ? argsJson : "";
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return raw.replace(/\s+/g, " ").trim() || `${tool}()`;
    }
    const obj = parsed as Record<string, unknown>;
    if (typeof obj.src_path === "string" && typeof obj.dst_path === "string") {
      return `${formatPath(obj.src_path)} → ${formatPath(obj.dst_path)}`;
    }
    if (typeof obj.path === "string" && obj.path) return formatPath(obj.path);
    if (typeof obj.command === "string" && obj.command) {
      return obj.command.replace(/\s+/g, " ").trim();
    }
    if (typeof obj.pattern === "string" && obj.pattern) {
      const p = typeof obj.path === "string" ? ` in ${formatPath(obj.path)}` : "";
      return `/${obj.pattern}/${p}`;
    }
    if (typeof obj.target_id === "string" && obj.target_id) return `target_id=${obj.target_id}`;
    if (typeof obj.web_url === "string" && obj.web_url) return obj.web_url;
    if (typeof obj.job_id === "string" && obj.job_id) return `job_id=${obj.job_id}`;
    const keys = Object.keys(obj);
    if (keys.length === 0) return `${tool}()`;
    return keys.map((k) => `${k}=${JSON.stringify(obj[k])}`).join(" ");
  } catch {
    return raw.replace(/\s+/g, " ").trim();
  }
}

export function providerDisplayLabel(
  provider?: WebSessionProvider,
  clientName?: string
): { label: string; cls: string } {
  if (provider === "gemini") return { label: "Gemini", cls: "is-gemini" };
  if (provider === "claude") return { label: "Claude", cls: "is-claude" };
  if (provider === "chatgpt") return { label: "ChatGPT", cls: "is-chatgpt" };
  if (clientName) {
    const lower = clientName.toLowerCase();
    if (lower.includes("gemini")) return { label: "Gemini", cls: "is-gemini" };
    if (lower.includes("claude")) return { label: "Claude", cls: "is-claude" };
    if (lower.includes("chatgpt") || lower.includes("codex") || lower.includes("openai")) {
      return { label: clientName, cls: "is-chatgpt" };
    }
    return { label: clientName, cls: "" };
  }
  return { label: "网页会话", cls: "" };
}

export function resolveSessionTitleText(
  s: LogicalSession,
  customTitles: Record<string, string>
): string {
  for (const sid of s.sids) {
    const custom = customTitles[sid]?.trim();
    if (custom) return custom;
  }
  if (s.webTitle?.trim()) return s.webTitle.trim();
  if (s.rawTitle) return s.rawTitle;
  const timeLabel = formatHHMM(s.startedAt || s.lastSeen);
  return timeLabel ? `会话 ${s.indexInWorkspace} · ${timeLabel}` : `会话 ${s.indexInWorkspace}`;
}

export function computeJobLiveElapsed(
  job: BackgroundJobItem,
  nowTick: number,
  jobsFetchedAt: number
): number {
  if (job.status !== "running") return job.elapsedMs;
  return job.elapsedMs + Math.max(0, nowTick - jobsFetchedAt);
}

/** 子代理无运行中工具调用/后台任务时的短静默窗口（90 秒），超窗自动停表但保留后端 30 分钟保活 */
export const SUBAGENT_IDLE_RUNNING_WINDOW_MS = 90_000;

export function findSubagentRunningJob(
  sa: SubagentMember,
  jobs: BackgroundJobItem[]
): BackgroundJobItem | undefined {
  if (jobs.length === 0 || sa.sids.length === 0) return undefined;
  const fullSet = new Set(sa.sids);
  const shortSet = new Set(sa.sids.map(shortSid));
  return jobs.find(
    (j) =>
      j.status === "running" &&
      Boolean(j.sessionId && (fullSet.has(j.sessionId) || shortSet.has(shortSid(j.sessionId))))
  );
}

export function subagentHasRunningJob(
  sa: SubagentMember,
  jobs: BackgroundJobItem[]
): boolean {
  return Boolean(findSubagentRunningJob(sa, jobs));
}

export function isSubagentLiveRunning(
  sa: SubagentMember,
  nowMs: number,
  hasRunningJob: boolean
): boolean {
  if (!sa.active || sa.status === "archived" || sa.status === "ended") {
    return false;
  }
  if ((sa.runningCalls ?? 0) > 0 || hasRunningJob) {
    return true;
  }
  return sa.lastSeen > 0 && nowMs - sa.lastSeen <= SUBAGENT_IDLE_RUNNING_WINDOW_MS;
}

export function computeSubagentElapsed(
  sa: SubagentMember,
  nowTick: number,
  isLive: boolean
): number {
  const start = sa.createdAt || sa.lastSeen;
  if (!start) return 0;
  if (isLive) return Math.max(0, nowTick - start);
  return Math.max(0, (sa.lastSeen || start) - start);
}

export function buildNewDefaultChatPrompt(mentionOverride?: string): string {
  const mention =
    mentionOverride !== undefined
      ? normalizeConnectorMention(mentionOverride)
      : loadConnectorMention();
  return `${mention} 在默认工作区开启新会话。请先调用 target_bind 传入 web_title 同步简短会话标题（若环境上下文含 /working_dir/c_<id> 请一并传入 web_chat_id）。我的需求：`;
}

export function buildNewProjectChatPrompt(
  project: TargetItem,
  mentionOverride?: string
): string {
  const mention =
    mentionOverride !== undefined
      ? normalizeConnectorMention(mentionOverride)
      : loadConnectorMention();
  const name = projectDisplayName(project);
  return `${mention} 请调用 target_bind(target_id="${project.id}") 绑定项目「${name}」，传入 web_title 同步简短会话标题（若环境上下文含 /working_dir/c_<id> 请一并传入 web_chat_id）。我的需求：`;
}

export function buildBindSessionPrompt(
  session: LogicalSession,
  project: TargetItem | null,
  mentionOverride?: string
): string {
  const mention =
    mentionOverride !== undefined
      ? normalizeConnectorMention(mentionOverride)
      : loadConnectorMention();
  if (project) {
    const name = projectDisplayName(project);
    return `${mention} 绑定项目「${name}」(target_id: ${project.id}) 下的会话 ${shortSid(session.id)}，继续处理：`;
  }
  return `${mention} 绑定默认工作区会话 ${shortSid(session.id)}，继续处理：`;
}
