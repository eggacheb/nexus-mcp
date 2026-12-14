import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { ThemeMode } from "../design/theme";
import {
  apiDelete,
  apiGet,
  apiPost,
  formatByteSize,
  formatLiveElapsed,
  formatRelativeTime,
  parseTimestampMs,
  sessionCreatedAtMs,
  sessionLastSeenMs,
} from "../lib/api";
import type {
  BackgroundJobItem,
  JobKillResponse,
  JobOutputResponse,
  JobsListResponse,
  NodeItem,
  NodesSnapshot,
  SessionItem,
  StatusPayload,
  TargetItem,
  TargetsResponse,
  ToolCallRecord,
  WebSessionProvider,
} from "../lib/api";
import {
  IconActivity,
  IconArchive,
  IconCheck,
  IconChevronDown,
  IconCompose,
  IconCopy,
  IconEdit,
  IconExternalLink,
  IconFilter,
  IconFolder,
  IconFolderOpen,
  IconFolderPlus,
  IconLink,
  IconMessage,
  IconMonitor,
  IconMoon,
  IconMoreHorizontal,
  IconNavDashboard,
  IconNavGear,
  IconNavNewChat,
  IconNexusLogo,
  IconPin,
  IconPlus,
  IconRefresh,
  IconSearch,
  IconStop,
  IconSubagent,
  IconSun,
  IconTrash,
  IconX,
} from "../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  Collapse,
  ConfirmDialog,
  CopyButton,
  EmptyState,
  Modal,
  PageHead,
  Segmented,
  Select,
  StatusIndicator,
  TableCard,
  TextInput,
  useEscapeLayer,
  usePresence,
  useToast,
} from "../components/ui";
import { RemoteDirBrowserModal } from "../components/RemoteDirBrowserModal";
import { DashboardPage } from "./DashboardPage";
import { NodesPage } from "./NodesPage";
import { AccessPage } from "./AccessPage";
import { AdvancedPage } from "./AdvancedPage";

const DEFAULT_WORKSPACE_ID = "__default__";
const DEFAULT_MENTION = "@Nexus Mcp";
const MAX_VISIBLE_CHILDREN = 5;
const SESSION_MERGE_GAP_MS = 30 * 60 * 1000;
const SUBAGENT_BURST_WINDOW_MS = 20 * 1000;
const MAX_CLIENT_JOB_STREAM_CHARS = 360_000;
const PINNED_STORAGE_KEY = "nexus.pinnedSessions.v1";
const TITLES_STORAGE_KEY = "nexus.sessionTitles.v1";

type MainView = "workspace" | "jobs" | "dashboard" | "settings";
type SettingsSubTab = "nodes" | "access" | "advanced";
type InspectorTab = "tools" | "jobs" | "logs";
type JobsScopeMode = "session" | "global";
type AgentLaneFilter = "ALL" | "MAIN" | string;
type LogLevelFilter = "ALL" | "INFO" | "WARN" | "ERROR";

interface SubagentMember {
  sessionId: string;
  shortId: string;
  index: number;
  active: boolean;
  createdAt: number;
  lastSeen: number;
  agentRole?: string;
  colorIndex: number;
}

interface LogicalSession {
  id: string;
  sids: string[];
  mainSids: string[];
  subagents: SubagentMember[];
  targetId: string | null;
  active: boolean;
  startedAt: number;
  lastSeen: number;
  rawTitle?: string;
  clientName?: string;
  webProvider?: WebSessionProvider;
  webChatId?: string;
  webUrl?: string;
  webTitle?: string;
  indexInWorkspace: number;
}

interface JobStreamState {
  text: string;
  nextOffset: number;
  totalBytes: number;
  status: "running" | "exited";
  exitCode?: number | null;
  terminatedReason?: string | null;
  spillCapped: boolean;
  loading: boolean;
  followBottom: boolean;
}

type Selection =
  | { kind: "compose"; targetId: string | null }
  | { kind: "workspace"; id: string }
  | { kind: "session"; id: string }
  | null;

type ContextMenuState =
  | { x: number; y: number; menuKey?: string; kind: "default_workspace" }
  | { x: number; y: number; menuKey?: string; kind: "project"; project: TargetItem }
  | { x: number; y: number; menuKey?: string; kind: "session"; session: LogicalSession }
  | { x: number; y: number; menuKey?: string; kind: "blank" }
  | null;

interface StructuredLogRow {
  key: string;
  tsMs: number;
  fullTimestamp: string;
  shortTime: string;
  level: "DEBUG" | "INFO" | "WARN" | "ERROR";
  event: string;
  rest: string;
}

interface WorkspacePageProps {
  status: StatusPayload | null;
  svcBusy: boolean;
  onServiceAction: (action: "start" | "stop" | "restart" | "reload") => void;
  onRefreshStatus: () => void;
  themeMode: ThemeMode;
  resolvedTheme: "light" | "dark";
  onCycleTheme: (e?: React.MouseEvent<HTMLButtonElement>) => void;
}

const SETTINGS_TABS: { value: SettingsSubTab; label: string }[] = [
  { value: "nodes", label: "设备节点" },
  { value: "access", label: "入口与安全" },
  { value: "advanced", label: "运行参数" },
];

function loadJsonStorage<T>(key: string, fallback: T): T {
  try {
    const raw = window.localStorage.getItem(key);
    if (!raw) return fallback;
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

function saveJsonStorage(key: string, value: unknown): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // ignore storage quota errors
  }
}

function formatPath(p?: string): string {
  return (p ?? "").replace(/\\/g, "/");
}

function inferProjectName(rawPath: string): string {
  const cleaned = formatPath(rawPath).replace(/\/+$/, "");
  if (!cleaned) return "";
  const parts = cleaned.split("/").filter(Boolean);
  return parts[parts.length - 1] ?? "";
}

function generateProjectId(existingIds: Set<string>): string {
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

function shortSid(id: string): string {
  return id.length > 8 ? id.slice(0, 8) : id;
}

function projectDisplayName(t: TargetItem): string {
  return t.label?.trim() || inferProjectName(t.path) || t.id;
}

function formatHHMM(ms: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "";
  return d.toTimeString().slice(0, 5);
}

function formatHHMMSS(ms: number): string {
  if (!ms) return "--:--:--";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "--:--:--";
  return d.toTimeString().slice(0, 8);
}

function formatDuration(ms?: number): string {
  if (ms === undefined || ms < 0) return "";
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(2)}s`;
}

function toolCategoryClass(tool: string): string {
  if (tool === "read" || tool === "glob" || tool === "grep") return "cat-read";
  if (tool === "edit" || tool === "write" || tool === "file_transfer") return "cat-write";
  if (tool === "target_bind") return "cat-bind";
  return "cat-exec";
}

function summarizeToolArgs(tool: string, argsJson: string): string {
  try {
    const obj = JSON.parse(argsJson) as Record<string, unknown>;
    if (typeof obj.src_path === "string" && typeof obj.dst_path === "string") {
      return `${formatPath(obj.src_path)} → ${formatPath(obj.dst_path)}`;
    }
    if (typeof obj.path === "string" && obj.path) return formatPath(obj.path);
    if (typeof obj.command === "string" && obj.command) return obj.command.replace(/\s+/g, " ").trim();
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
    return argsJson.replace(/\s+/g, " ").trim();
  }
}

function providerDisplayLabel(provider?: WebSessionProvider, clientName?: string): { label: string; cls: string } {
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

const LOG_LINE_RE = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z)\s+\[(DEBUG|INFO|WARN|ERROR)\]\s+\[([^\]]+)\](?:\s+(.*))?$/;
const KV_TOKEN_RE = /([a-zA-Z0-9_]+)=("(?:\\.|[^"\\])*"|\S+)/g;

function parseRawLogLine(line: string, idx: number): StructuredLogRow {
  const m = LOG_LINE_RE.exec(line);
  if (!m) {
    return {
      key: `raw-${idx}`,
      tsMs: 0,
      fullTimestamp: "",
      shortTime: "--:--:--",
      level: "INFO",
      event: "log",
      rest: line,
    };
  }
  const [, iso, lvl, evt, tail = ""] = m;
  const parsedMs = Date.parse(iso);
  const tsMs = Number.isNaN(parsedMs) ? 0 : parsedMs;
  const d = tsMs ? new Date(tsMs) : null;
  const fullLocal = d ? `${d.toLocaleDateString()} ${d.toTimeString().slice(0, 8)}.${iso.slice(20, 23)}` : iso;
  return {
    key: `log-${idx}-${iso}`,
    tsMs,
    fullTimestamp: `${fullLocal} (${iso})`,
    shortTime: d ? d.toTimeString().slice(0, 8) : iso.slice(11, 19),
    level: lvl as StructuredLogRow["level"],
    event: evt,
    rest: tail,
  };
}

function renderColoredKeyValues(rest: string): React.ReactNode {
  if (!rest) return null;
  const nodes: React.ReactNode[] = [];
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  KV_TOKEN_RE.lastIndex = 0;

  while ((match = KV_TOKEN_RE.exec(rest)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(rest.slice(lastIndex, match.index));
    }
    const [, k, v] = match;
    let valCls = "ws-kv__v";
    if (k === "tool") valCls += " v-tool";
    else if (k === "path" || k === "cwd" || k === "target" || k === "target_id") valCls += " v-path";
    else if (k === "cmd" || k === "pattern") valCls += " v-cmd";
    else if (k === "ms") valCls += " v-ms";
    else if (k === "err") valCls += " v-err";
    else if (k === "sid") valCls += " v-sid";

    nodes.push(
      <span key={match.index} className="ws-kv">
        <span className="ws-kv__k">{k}=</span>
        <span className={valCls}>{k === "path" || k === "cwd" ? formatPath(v) : v}</span>
      </span>
    );
    lastIndex = KV_TOKEN_RE.lastIndex;
  }

  if (lastIndex < rest.length) {
    nodes.push(rest.slice(lastIndex));
  }
  return nodes;
}

function eventDisplay(event: string): { text: string; cls: string } {
  if (event === "tool.start") return { text: "▶ tool.start", cls: "evt-start" };
  if (event === "tool.ok") return { text: "✓ tool.ok", cls: "evt-ok" };
  if (event === "tool.err") return { text: "✕ tool.err", cls: "evt-err" };
  if (event.startsWith("session.") || event.startsWith("sse.")) return { text: `● ${event}`, cls: "evt-sess" };
  return { text: event, cls: "evt-other" };
}

function isExplicitSubagentItem(s: SessionItem): boolean {
  return Boolean(s.isSubagent || s.agentRole?.trim() || s.parentSessionId?.trim());
}

function buildLogicalSessions(
  rawSessions: SessionItem[],
  validTargetIds: Set<string>,
  customTitles: Record<string, string>,
  pinnedSet: Set<string>,
  firstSeenMap: Map<string, number>
): LogicalSession[] {
  const birthMsOf = (s: SessionItem): number => {
    const explicitCreated = parseTimestampMs(s.createdAt);
    if (explicitCreated) return explicitCreated;
    const cached = firstSeenMap.get(s.sessionId);
    if (cached && cached > 0) return cached;
    return sessionLastSeenMs(s);
  };

  const byId = new Map<string, SessionItem>();
  const byShortId = new Map<string, SessionItem>();
  for (const s of rawSessions) {
    byId.set(s.sessionId, s);
    byShortId.set(shortSid(s.sessionId), s);
  }

  const resolveWsKey = (s: SessionItem): string => {
    if (s.targetId && validTargetIds.has(s.targetId)) return s.targetId;
    if (s.parentSessionId) {
      const p = byId.get(s.parentSessionId) ?? byShortId.get(shortSid(s.parentSessionId));
      if (p?.targetId && validTargetIds.has(p.targetId)) return p.targetId;
    }
    return DEFAULT_WORKSPACE_ID;
  };

  const byWorkspace = new Map<string, SessionItem[]>();
  for (const s of rawSessions) {
    const wsKey = resolveWsKey(s);
    const list = byWorkspace.get(wsKey) ?? [];
    list.push(s);
    byWorkspace.set(wsKey, list);
  }

  const result: LogicalSession[] = [];

  for (const [wsKey, list] of byWorkspace.entries()) {
    const asc = [...list].sort((a, b) => {
      const ca = birthMsOf(a);
      const cb = birthMsOf(b);
      if (ca !== cb) return ca - cb;
      return a.sessionId.localeCompare(b.sessionId);
    });
    const clusters: SessionItem[][] = [];

    for (const item of asc) {
      const itemCreated = birthMsOf(item);
      const itemExplicitSub = isExplicitSubagentItem(item);
      const hasExplicitIdentity =
        !itemExplicitSub &&
        Boolean(
          item.webUrl ||
            item.webChatId ||
            item.webTitle?.trim() ||
            item.title?.trim() ||
            customTitles[item.sessionId]?.trim() ||
            pinnedSet.has(item.sessionId)
        );

      if (clusters.length === 0) {
        clusters.push([item]);
        continue;
      }

      // 显式指定了 parentSessionId 时直接归入父会话所在簇
      if (item.parentSessionId) {
        const pTrim = item.parentSessionId.trim();
        const matchedCluster = clusters.find((cl) =>
          cl.some((c) => c.sessionId === pTrim || shortSid(c.sessionId) === shortSid(pTrim))
        );
        if (matchedCluster) {
          matchedCluster.push(item);
          continue;
        }
      }

      const currentCluster = clusters[clusters.length - 1];
      const clusterMaxLastSeen = Math.max(0, ...currentCluster.map(sessionLastSeenMs));
      const clusterAnyActive = currentCluster.some((c) => c.active);
      const clusterWebKey = currentCluster.find((c) => !isExplicitSubagentItem(c) && (c.webUrl || c.webChatId));
      const itemWebKey = !itemExplicitSub ? item.webUrl || item.webChatId : undefined;

      // 若两个主会话都带了网页会话标识：相同则合并，不同则拆开
      if (clusterWebKey && itemWebKey) {
        const sameWeb =
          (clusterWebKey.webUrl && clusterWebKey.webUrl === item.webUrl) ||
          (clusterWebKey.webChatId && clusterWebKey.webChatId === item.webChatId);
        if (sameWeb) {
          currentCluster.push(item);
        } else {
          clusters.push([item]);
        }
        continue;
      }

      const withinWindow =
        clusterAnyActive ||
        clusterMaxLastSeen === 0 ||
        itemCreated === 0 ||
        Math.max(0, itemCreated - clusterMaxLastSeen) <= SESSION_MERGE_GAP_MS;

      if (itemExplicitSub && withinWindow) {
        currentCluster.push(item);
        continue;
      }

      const clusterHasTitle = currentCluster.some(
        (c) =>
          !isExplicitSubagentItem(c) &&
          Boolean(c.webTitle?.trim() || c.title?.trim() || customTitles[c.sessionId]?.trim())
      );

      if (withinWindow && !(hasExplicitIdentity && clusterHasTitle)) {
        currentCluster.push(item);
      } else {
        clusters.push([item]);
      }
    }

    clusters.forEach((cluster, idx) => {
      const nonExplicitCandidates = cluster.filter((c) => !isExplicitSubagentItem(c));
      const pool = nonExplicitCandidates.length > 0 ? nonExplicitCandidates : cluster;
      const anchor =
        pool.find(
          (c) =>
            c.webUrl ||
            c.webChatId ||
            c.webTitle?.trim() ||
            customTitles[c.sessionId]?.trim() ||
            pinnedSet.has(c.sessionId) ||
            c.title?.trim()
        ) ?? pool[0];

      const others = cluster.filter((c) => c.sessionId !== anchor.sessionId);
      const activeTotal = cluster.filter((c) => c.active).length;

      const mainSids: string[] = [anchor.sessionId];
      let mainMaxLastSeen = sessionLastSeenMs(anchor);
      let mainAnyActive = anchor.active;
      const rawSubagents: SessionItem[] = [];

      for (const c of others) {
        const cCreated = birthMsOf(c);
        const cLastSeen = sessionLastSeenMs(c);
        const explicitSub = isExplicitSubagentItem(c);
        const concurrentActive = (mainAnyActive && c.active) || (activeTotal >= 2 && c.active);
        const overlappedMain =
          cCreated > 0 &&
          mainMaxLastSeen > 0 &&
          cCreated <= mainMaxLastSeen + 5_000 &&
          mainMaxLastSeen > cCreated + 1_500;
        const burstWithSibling = others.some(
          (sib) =>
            sib.sessionId !== c.sessionId &&
            Math.abs(birthMsOf(sib) - cCreated) <= SUBAGENT_BURST_WINDOW_MS
        );

        if (explicitSub || concurrentActive || overlappedMain || burstWithSibling) {
          rawSubagents.push(c);
        } else {
          mainSids.push(c.sessionId);
          mainMaxLastSeen = Math.max(mainMaxLastSeen, cLastSeen);
          if (c.active) mainAnyActive = true;
        }
      }

      const subagents: SubagentMember[] = rawSubagents
        .sort((a, b) => {
          const ba = birthMsOf(a);
          const bb = birthMsOf(b);
          if (ba !== bb) return ba - bb;
          return a.sessionId.localeCompare(b.sessionId);
        })
        .map((sa, sIdx) => ({
          sessionId: sa.sessionId,
          shortId: shortSid(sa.sessionId),
          index: sIdx + 1,
          active: sa.active,
          createdAt: birthMsOf(sa),
          lastSeen: sessionLastSeenMs(sa),
          agentRole: sa.agentRole?.trim() || undefined,
          colorIndex: sIdx % 6,
        }));

      const sids = [...mainSids, ...subagents.map((sa) => sa.sessionId)];
      const active = cluster.some((c) => c.active);
      const birthTimes = cluster.map(birthMsOf).filter((t) => t > 0);
      const seenTimes = cluster.map(sessionLastSeenMs).filter((t) => t > 0);
      const startedAt = birthTimes.length > 0 ? Math.min(...birthTimes) : 0;
      const lastSeen = seenTimes.length > 0 ? Math.max(...seenTimes) : 0;
      const mainPool = cluster.filter((c) => mainSids.includes(c.sessionId));
      const metaSource =
        [...mainPool].reverse().find((c) => c.webUrl || c.webChatId || c.webTitle || c.webProvider) ??
        [...cluster].reverse().find((c) => c.webUrl || c.webChatId || c.webTitle || c.webProvider);
      const rawTitle =
        metaSource?.webTitle?.trim() ||
        mainPool.find((c) => c.title?.trim())?.title?.trim() ||
        cluster.find((c) => c.title?.trim())?.title?.trim();
      const clientName = cluster
        .find((c) => c.clientName?.trim() && c.clientName !== "未知")
        ?.clientName?.trim();

      result.push({
        id: anchor.sessionId,
        sids,
        mainSids,
        subagents,
        targetId: wsKey === DEFAULT_WORKSPACE_ID ? null : wsKey,
        active,
        startedAt,
        lastSeen,
        rawTitle,
        clientName,
        webProvider: metaSource?.webProvider,
        webChatId: metaSource?.webChatId,
        webUrl: metaSource?.webUrl,
        webTitle: metaSource?.webTitle,
        indexInWorkspace: idx + 1,
      });
    });
  }

  return result.sort((a, b) => {
    if (a.active !== b.active) return a.active ? -1 : 1;
    return b.lastSeen - a.lastSeen;
  });
}

function buildNewDefaultChatPrompt(): string {
  return `${DEFAULT_MENTION} 在默认工作区开启新会话。分析我的需求后，请调用 target_bind 传入 web_title 同步简短会话标题，并保持网页会话标题一致。我的需求：`;
}

function buildNewProjectChatPrompt(project: TargetItem): string {
  const name = projectDisplayName(project);
  return `${DEFAULT_MENTION} 请调用 target_bind(target_id="${project.id}") 绑定项目「${name}」，并根据我的需求传入 web_title 同步简短会话标题（同时保持网页会话标题一致）。我的需求：`;
}

function buildBindSessionPrompt(session: LogicalSession, project: TargetItem | null): string {
  if (project) {
    const name = projectDisplayName(project);
    return `${DEFAULT_MENTION} 绑定项目「${name}」(target_id: ${project.id}) 下的会话 ${shortSid(session.id)}，继续处理：`;
  }
  return `${DEFAULT_MENTION} 绑定默认工作区会话 ${shortSid(session.id)}，继续处理：`;
}

interface ParsedRouteState {
  mainView: MainView;
  settingsTab: SettingsSubTab;
  inspectorTab: InspectorTab;
  selection: Selection;
}

function safeDecodeSegment(seg: string): string {
  try {
    return decodeURIComponent(seg);
  } catch {
    return seg;
  }
}

function parseRouteFromPathname(pathname: string): ParsedRouteState {
  const segs = pathname
    .split("/")
    .map((s) => s.trim())
    .filter(Boolean);

  if (segs[0] === "jobs") {
    return { mainView: "jobs", settingsTab: "nodes", inspectorTab: "tools", selection: null };
  }
  if (segs[0] === "dashboard") {
    return { mainView: "dashboard", settingsTab: "nodes", inspectorTab: "tools", selection: null };
  }
  if (segs[0] === "settings") {
    const sub = segs[1];
    const settingsTab: SettingsSubTab =
      sub === "access" || sub === "advanced" || sub === "nodes" ? sub : "nodes";
    return { mainView: "settings", settingsTab, inspectorTab: "tools", selection: null };
  }
  if (segs[0] === "new") {
    const tid = segs[1] ? safeDecodeSegment(segs[1]) : null;
    return {
      mainView: "workspace",
      settingsTab: "nodes",
      inspectorTab: "tools",
      selection: {
        kind: "compose",
        targetId: !tid || tid === "default" ? null : tid,
      },
    };
  }
  if (segs[0] === "workspaces" || segs[0] === "workspace") {
    const rawId = segs[1] ? safeDecodeSegment(segs[1]) : "default";
    return {
      mainView: "workspace",
      settingsTab: "nodes",
      inspectorTab: "tools",
      selection: {
        kind: "workspace",
        id: rawId === "default" || rawId === DEFAULT_WORKSPACE_ID ? DEFAULT_WORKSPACE_ID : rawId,
      },
    };
  }
  if ((segs[0] === "sessions" || segs[0] === "session") && segs[1]) {
    const sid = safeDecodeSegment(segs[1]);
    const tabSeg = segs[2];
    const inspectorTab: InspectorTab =
      tabSeg === "jobs" || tabSeg === "logs" || tabSeg === "tools" ? tabSeg : "tools";
    return {
      mainView: "workspace",
      settingsTab: "nodes",
      inspectorTab,
      selection: { kind: "session", id: sid },
    };
  }

  return { mainView: "workspace", settingsTab: "nodes", inspectorTab: "tools", selection: null };
}

function buildPathnameFromState(opts: {
  mainView: MainView;
  settingsTab: SettingsSubTab;
  inspectorTab: InspectorTab;
  selection: Selection;
  resolvedSessionId?: string | null;
}): string | null {
  const { mainView, settingsTab, inspectorTab, selection, resolvedSessionId } = opts;
  if (mainView === "jobs") return "/jobs";
  if (mainView === "dashboard") return "/dashboard";
  if (mainView === "settings") return `/settings/${settingsTab}`;

  if (!selection) return null;
  if (selection.kind === "compose") {
    return selection.targetId ? `/new/${encodeURIComponent(selection.targetId)}` : "/new";
  }
  if (selection.kind === "workspace") {
    return selection.id === DEFAULT_WORKSPACE_ID
      ? "/workspaces/default"
      : `/workspaces/${encodeURIComponent(selection.id)}`;
  }
  if (selection.kind === "session") {
    const slug = shortSid(resolvedSessionId || selection.id);
    const base = `/sessions/${encodeURIComponent(slug)}`;
    if (inspectorTab === "jobs") return `${base}/jobs`;
    if (inspectorTab === "logs") return `${base}/logs`;
    return base;
  }
  return null;
}

export function WorkspacePage({
  status,
  svcBusy,
  onServiceAction,
  onRefreshStatus,
  themeMode,
  resolvedTheme,
  onCycleTheme,
}: WorkspacePageProps) {
  const toast = useToast();

  const initialRoute = useMemo(
    () =>
      parseRouteFromPathname(typeof window !== "undefined" ? window.location.pathname : "/"),
    []
  );

  // 主视图与子视图（从浏览器 URL 路由初始化，支持刷新与直达任意路径）
  const [mainView, setMainView] = useState<MainView>(initialRoute.mainView);
  const [settingsTab, setSettingsTab] = useState<SettingsSubTab>(initialRoute.settingsTab);
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>(initialRoute.inspectorTab);
  const [jobsScope, setJobsScope] = useState<JobsScopeMode>("session");
  const [agentFilter, setAgentFilter] = useState<AgentLaneFilter>("ALL");
  const [levelFilter, setLevelFilter] = useState<LogLevelFilter>("ALL");

  // 核心数据
  const [targets, setTargets] = useState<TargetItem[]>([]);
  const [defaultRoot, setDefaultRoot] = useState("");
  const [rawSessions, setRawSessions] = useState<SessionItem[]>([]);
  const [logsText, setLogsText] = useState("");
  const [toolCalls, setToolCalls] = useState<ToolCallRecord[]>([]);
  const [expandedCards, setExpandedCards] = useState<Record<string, boolean>>({});
  const [loading, setLoading] = useState(true);

  // 后台进程与实时增量日志流状态
  const [bgJobs, setBgJobs] = useState<BackgroundJobItem[]>([]);
  const [jobsFetchedAt, setJobsFetchedAt] = useState<number>(() => Date.now());
  const [nowTick, setNowTick] = useState<number>(() => Date.now());
  const [expandedJobs, setExpandedJobs] = useState<Record<string, boolean>>({});
  const [jobStreams, setJobStreams] = useState<Record<string, JobStreamState>>({});
  const [killingJobs, setKillingJobs] = useState<Record<string, boolean>>({});
  const [collapsedSubTrees, setCollapsedSubTrees] = useState<Record<string, boolean>>({});
  const jobStreamsRef = useRef<Record<string, JobStreamState>>({});
  jobStreamsRef.current = jobStreams;
  const jobPreRefs = useRef<Record<string, HTMLPreElement | null>>({});

  // 本地持久化：置顶会话 & 自定义会话标题
  const [pinnedIds, setPinnedIds] = useState<string[]>(() =>
    loadJsonStorage<string[]>(PINNED_STORAGE_KEY, [])
  );
  const [customTitles, setCustomTitles] = useState<Record<string, string>>(() =>
    loadJsonStorage<Record<string, string>>(TITLES_STORAGE_KEY, {})
  );

  // 侧栏状态
  const [focusActive, setFocusActive] = useState(false);
  const [showSearch, setShowSearch] = useState(false);
  const [search, setSearch] = useState("");
  const [collapsedFolders, setCollapsedFolders] = useState<Record<string, boolean>>({});
  const [expandedAllFolders, setExpandedAllFolders] = useState<Record<string, boolean>>({});
  const [selection, setSelection] = useState<Selection>(initialRoute.selection);
  const [composeCopied, setComposeCopied] = useState(false);
  const composeCopyTimerRef = useRef<number | null>(null);
  const [composeTask, setComposeTask] = useState("");
  const [projPickerOpen, setProjPickerOpen] = useState(false);
  const [projPickerQuery, setProjPickerQuery] = useState("");
  const [projHighlightIdx, setProjHighlightIdx] = useState(0);
  const projPopoverRef = useRef<HTMLDivElement | null>(null);
  const projPillBtnRef = useRef<HTMLButtonElement | null>(null);
  const heroProjBtnRef = useRef<HTMLButtonElement | null>(null);
  const projSearchInputRef = useRef<HTMLInputElement | null>(null);
  const projPopoverPresence = usePresence(projPickerOpen, 120);

  // 右键 / ⋯ 菜单（支持退出淡出动画与同按钮二次点击收起）
  const [ctxMenu, setCtxMenu] = useState<ContextMenuState>(null);
  const lastCtxMenuRef = useRef<NonNullable<ContextMenuState> | null>(null);
  if (ctxMenu) {
    lastCtxMenuRef.current = ctxMenu;
  }
  const ctxPresence = usePresence(Boolean(ctxMenu), 110);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [clampedPos, setClampedPos] = useState<{ left: number; top: number } | null>(null);

  // 设置页常驻 PageHead 插槽与已访问子页保活
  const [settingsMetaSlot, setSettingsMetaSlot] = useState<HTMLDivElement | null>(null);
  const [settingsActionsSlot, setSettingsActionsSlot] = useState<HTMLDivElement | null>(null);
  const [nodesHeadFused, setNodesHeadFused] = useState(true);
  const [visitedSettingsTabs, setVisitedSettingsTabs] = useState<Record<SettingsSubTab, boolean>>(() => ({
    nodes: initialRoute.settingsTab === "nodes",
    access: initialRoute.settingsTab === "access",
    advanced: initialRoute.settingsTab === "advanced",
  }));

  useEffect(() => {
    if (mainView !== "settings") return;
    setVisitedSettingsTabs((prev) =>
      prev[settingsTab] ? prev : { ...prev, [settingsTab]: true }
    );
  }, [mainView, settingsTab]);

  // 行内微交互：就地复制高亮 & 刷新旋转 & 主题切换轻弹
  const [jobsRefreshing, setJobsRefreshing] = useState(false);
  const [themePop, setThemePop] = useState(false);
  const themePopTimerRef = useRef<number | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const copiedTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (composeCopyTimerRef.current) window.clearTimeout(composeCopyTimerRef.current);
      if (themePopTimerRef.current) window.clearTimeout(themePopTimerRef.current);
      if (copiedTimerRef.current) window.clearTimeout(copiedTimerRef.current);
    };
  }, []);

  // 重命名会话弹窗
  const [renameModal, setRenameModal] = useState<{ open: boolean; session: LogicalSession | null; value: string }>({
    open: false,
    session: null,
    value: "",
  });

  // 关联网页会话直达链接弹窗
  const [webLinkModal, setWebLinkModal] = useState<{
    open: boolean;
    session: LogicalSession | null;
    webUrl: string;
    webChatId: string;
    saving: boolean;
  }>({ open: false, session: null, webUrl: "", webChatId: "", saving: false });

  // 搜索与忙碌状态
  const [logFilter, setLogFilter] = useState("");
  const [logBusy, setLogBusy] = useState(false);
  const [busySid, setBusySid] = useState<string | null>(null);
  const [pruning, setPruning] = useState(false);

  // 终端自动滚动与鼠标参与暂停控制
  const termViewportRef = useRef<HTMLDivElement | null>(null);
  const [pinnedToBottom, setPinnedToBottom] = useState(true);
  const [mouseInTerminal, setMouseInTerminal] = useState(false);
  const [pointerDownInTerminal, setPointerDownInTerminal] = useState(false);
  const forceScrollBottomRef = useRef(true);
  const mouseEngaged = mouseInTerminal || pointerDownInTerminal;
  const mouseEngagedRef = useRef(false);
  mouseEngagedRef.current = mouseEngaged;

  // 远端设备节点缓存与新建/编辑项目弹窗
  const [remoteNodes, setRemoteNodes] = useState<NodeItem[]>([]);
  const [pendingKnocksCount, setPendingKnocksCount] = useState(0);
  const [remoteBrowseOpen, setRemoteBrowseOpen] = useState(false);

  const [projectModal, setProjectModal] = useState<{
    open: boolean;
    editingId: string | null;
    nodeId: string;
    path: string;
    label: string;
    saving: boolean;
  }>({ open: false, editingId: null, nodeId: "local", path: "", label: "", saving: false });

  const [deleteConfirm, setDeleteConfirm] = useState<TargetItem | null>(null);

  const nodeMap = useMemo(() => new Map(remoteNodes.map((n) => [n.id, n])), [remoteNodes]);
  const targetMap = useMemo(() => new Map(targets.map((t) => [t.id, t])), [targets]);
  const validTargetIds = useMemo(() => new Set(targets.map((t) => t.id)), [targets]);
  const pinnedSet = useMemo(() => new Set(pinnedIds), [pinnedIds]);

  const firstSeenAtRef = useRef<Map<string, number>>(new Map());

  const logicalSessions = useMemo(() => {
    const map = firstSeenAtRef.current;
    for (const s of rawSessions) {
      const ts = sessionCreatedAtMs(s);
      if (ts > 0) {
        const prev = map.get(s.sessionId);
        if (!prev || ts < prev) {
          map.set(s.sessionId, ts);
        }
      }
    }
    return buildLogicalSessions(rawSessions, validTargetIds, customTitles, pinnedSet, map);
  }, [rawSessions, validTargetIds, customTitles, pinnedSet]);

  const activeLogicalCount = useMemo(
    () => logicalSessions.filter((s) => s.active).length,
    [logicalSessions]
  );

  const selectedSession = useMemo(
    () =>
      selection?.kind === "session"
        ? logicalSessions.find(
            (s) =>
              s.id === selection.id ||
              s.sids.includes(selection.id) ||
              shortSid(s.id) === selection.id ||
              s.sids.some((sid) => shortSid(sid) === selection.id)
          ) ?? null
        : null,
    [selection, logicalSessions]
  );

  const loadAll = useCallback(async (silent = false) => {
    try {
      const [tRes, sRes, nRes, jRes] = await Promise.all([
        apiGet<TargetsResponse>("/api/targets"),
        apiGet<{ sessions: SessionItem[] }>("/api/sessions"),
        apiGet<NodesSnapshot>("/api/nodes").catch(() => ({
          nodes: [],
          knocks: [],
          hubUrl: "",
          lanUrls: [],
        })),
        apiGet<JobsListResponse>("/api/jobs").catch(() => ({
          runningCount: 0,
          jobs: [],
        })),
      ]);
      const now = Date.now();
      setTargets(tRes.targets ?? []);
      setDefaultRoot(tRes.defaultRoot ?? "");
      setRawSessions(sRes.sessions ?? []);
      setRemoteNodes(nRes.nodes ?? []);
      setPendingKnocksCount((nRes.knocks ?? []).length);
      setBgJobs(jRes.jobs ?? []);
      setJobsFetchedAt(now);
      setNowTick(now);
    } catch (err) {
      if (!silent) toast((err as Error).message, "error");
    } finally {
      setLoading(false);
    }
  }, [toast]);

  const pullJobOutput = useCallback(async (jobId: string, fromOffset?: number) => {
    const cur = jobStreamsRef.current[jobId];
    if (cur?.loading) return;
    const reqOffset = fromOffset !== undefined ? fromOffset : (cur?.nextOffset ?? 0);
    setJobStreams((prev) => ({
      ...prev,
      [jobId]: prev[jobId]
        ? { ...prev[jobId], loading: true }
        : {
            text: "",
            nextOffset: 0,
            totalBytes: 0,
            status: "running",
            spillCapped: false,
            loading: true,
            followBottom: true,
          },
    }));

    try {
      const res = await apiGet<JobOutputResponse>(
        `/api/jobs/${encodeURIComponent(jobId)}/output?offset=${reqOffset}&maxBytes=65536`
      );
      setJobStreams((prev) => {
        const existing = prev[jobId];
        const baseText = reqOffset === 0 ? "" : (existing?.text ?? "");
        let combined = baseText + (res.output ?? "");
        if (combined.length > MAX_CLIENT_JOB_STREAM_CHARS) {
          combined =
            "[…前端仅保留最新 360 KB 实时输出缓冲，完整输出已落盘…]\n" +
            combined.slice(combined.length - MAX_CLIENT_JOB_STREAM_CHARS);
        }
        const follow = existing?.followBottom ?? true;
        if (follow && res.output) {
          window.requestAnimationFrame(() => {
            const pre = jobPreRefs.current[jobId];
            if (pre) pre.scrollTop = pre.scrollHeight;
          });
        }
        return {
          ...prev,
          [jobId]: {
            text: combined,
            nextOffset: res.nextOffset ?? reqOffset,
            totalBytes: res.totalBytes ?? 0,
            status: res.status ?? "exited",
            exitCode: res.exitCode,
            terminatedReason: res.terminatedReason,
            spillCapped: Boolean(res.spillCapped),
            loading: false,
            followBottom: follow,
          },
        };
      });
    } catch {
      setJobStreams((prev) =>
        prev[jobId] ? { ...prev, [jobId]: { ...prev[jobId], loading: false } } : prev
      );
    }
  }, []);

  const toggleJobExpand = useCallback(
    (job: BackgroundJobItem) => {
      setExpandedJobs((prev) => {
        const nextOpen = !prev[job.jobId];
        if (nextOpen) {
          const existing = jobStreamsRef.current[job.jobId];
          void pullJobOutput(job.jobId, existing ? existing.nextOffset : 0);
        }
        return { ...prev, [job.jobId]: nextOpen };
      });
    },
    [pullJobOutput]
  );

  const handleKillJob = useCallback(
    async (job: BackgroundJobItem, e?: React.MouseEvent) => {
      if (e) e.stopPropagation();
      setKillingJobs((prev) => ({ ...prev, [job.jobId]: true }));
      try {
        const res = await apiPost<JobKillResponse>(
          `/api/jobs/${encodeURIComponent(job.jobId)}/kill`,
          {}
        );
        toast(
          res.killed ? `已终止进程树 ${job.jobId}` : `进程 ${job.jobId} 已经结束`,
          "info"
        );
        await loadAll(true);
        if (expandedJobs[job.jobId]) {
          const existing = jobStreamsRef.current[job.jobId];
          void pullJobOutput(job.jobId, existing ? existing.nextOffset : 0);
        }
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setKillingJobs((prev) => {
          const next = { ...prev };
          delete next[job.jobId];
          return next;
        });
      }
    },
    [expandedJobs, loadAll, pullJobOutput, toast]
  );

  const handleTerminateSubagent = useCallback(
    async (sa: SubagentMember, e?: React.MouseEvent) => {
      if (e) e.stopPropagation();
      setBusySid(sa.sessionId);
      try {
        await apiDelete(`/api/sessions/${encodeURIComponent(sa.sessionId)}`);
        toast(`已中断子代理 #${sa.index} (${sa.shortId})`, "info");
        if (agentFilter === sa.sessionId) {
          setAgentFilter("ALL");
        }
        await loadAll(true);
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setBusySid(null);
      }
    },
    [agentFilter, loadAll, toast]
  );

  const loadInspectorData = useCallback(
    async (sids: string[], silent = false) => {
      if (!silent) setLogBusy(true);
      try {
        const sidsParam = sids.length > 0 ? `&sids=${encodeURIComponent(sids.join(","))}` : "";
        const [logsRes, callsRes] = await Promise.all([
          apiGet<{ lines?: string[]; text?: string }>("/api/logs?limit=600"),
          apiGet<{ calls?: ToolCallRecord[] }>(`/api/tool-calls?limit=200${sidsParam}`).catch(() => ({
            calls: [],
          })),
        ]);
        setLogsText(logsRes.lines ? logsRes.lines.join("\n") : (logsRes.text ?? ""));
        setToolCalls(callsRes.calls ?? []);
      } catch {
        // ignore background polling error
      } finally {
        if (!silent) setLogBusy(false);
      }
    },
    []
  );

  const selectedSidsKey = selectedSession ? selectedSession.sids.join(",") : "";

  // 切换会话或切换「工具调用 / 终端日志」Tab 时重置到底部跟随
  useEffect(() => {
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
  }, [selectedSession?.id, inspectorTab]);

  // 释放鼠标按键时解除拖拽锁定（即使指针移出终端区域）
  useEffect(() => {
    if (!pointerDownInTerminal) return;
    const release = () => setPointerDownInTerminal(false);
    window.addEventListener("pointerup", release);
    window.addEventListener("pointercancel", release);
    return () => {
      window.removeEventListener("pointerup", release);
      window.removeEventListener("pointercancel", release);
    };
  }, [pointerDownInTerminal]);

  const globalRunningJobs = useMemo(
    () => bgJobs.filter((j) => j.status === "running"),
    [bgJobs]
  );

  const hasActiveSubagents = useMemo(
    () => logicalSessions.some((s) => s.subagents.some((sa) => sa.active)),
    [logicalSessions]
  );

  // 本地 1 秒跳秒计时器（仅在存在运行中后台进程或活跃子代理时激活，空闲零开销）
  useEffect(() => {
    if (globalRunningJobs.length === 0 && !hasActiveSubagents) return;
    const t = setInterval(() => setNowTick(Date.now()), 1000);
    return () => clearInterval(t);
  }, [globalRunningJobs.length, hasActiveSubagents]);

  // 已展开后台进程的实时字节流增量轮询（按 offset 游标续读，不重刷整页）
  const expandedJobIdsKey = useMemo(
    () =>
      Object.entries(expandedJobs)
        .filter(([, open]) => open)
        .map(([jid]) => jid)
        .sort()
        .join("|"),
    [expandedJobs]
  );

  useEffect(() => {
    if (!expandedJobIdsKey) return;
    const openIds = expandedJobIdsKey.split("|").filter(Boolean);
    const timer = setInterval(() => {
      for (const jid of openIds) {
        const st = jobStreamsRef.current[jid];
        const meta = bgJobs.find((j) => j.jobId === jid);
        if (!st) {
          void pullJobOutput(jid, 0);
        } else if (
          !st.loading &&
          (st.status === "running" || meta?.status === "running" || st.nextOffset < st.totalBytes)
        ) {
          void pullJobOutput(jid, st.nextOffset);
        }
      }
    }, 1200);
    return () => clearInterval(timer);
  }, [expandedJobIdsKey, bgJobs, pullJobOutput]);

  useEffect(() => {
    const sids = selectedSidsKey ? selectedSidsKey.split(",") : [];
    void loadAll();
    void loadInspectorData(sids, true);
    const pollMs = globalRunningJobs.length > 0 ? 2200 : 3500;
    const timer = setInterval(() => {
      void loadAll(true);
      // 鼠标参与（悬停 / 拖拽选区 / 展开查看）期间暂停终端自动刷新，防止内容跳动
      if (!mouseEngagedRef.current) {
        void loadInspectorData(sids, true);
      }
    }, pollMs);
    return () => clearInterval(timer);
  }, [loadAll, loadInspectorData, selectedSidsKey, globalRunningJobs.length]);

  // 鼠标离开终端后立即静默补拉一次最新日志
  const prevMouseEngagedRef = useRef(false);
  useEffect(() => {
    if (prevMouseEngagedRef.current && !mouseEngaged) {
      const sids = selectedSidsKey ? selectedSidsKey.split(",") : [];
      void loadInspectorData(sids, true);
    }
    prevMouseEngagedRef.current = mouseEngaged;
  }, [mouseEngaged, selectedSidsKey, loadInspectorData]);

  useEscapeLayer(Boolean(ctxMenu), () => setCtxMenu(null));
  useEscapeLayer(projPickerOpen, () => {
    setProjPickerOpen(false);
    projPillBtnRef.current?.focus();
  });

  useLayoutEffect(() => {
    if (!ctxMenu) return;
    const el = menuRef.current;
    const w = el ? el.offsetWidth : 204;
    const h = el ? el.offsetHeight : 190;
    const left = Math.max(8, Math.min(ctxMenu.x, window.innerWidth - w - 8));
    const top = Math.max(8, Math.min(ctxMenu.y, window.innerHeight - h - 8));
    setClampedPos({ left, top });
  }, [ctxMenu]);

  useEffect(() => {
    if (!ctxPresence.mounted) {
      setClampedPos(null);
    }
  }, [ctxPresence.mounted]);

  useEffect(() => {
    if (!ctxMenu) return;
    const close = () => setCtxMenu(null);
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (target && menuRef.current?.contains(target)) return;
      close();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (!menuRef.current) return;
      if (e.key !== "ArrowDown" && e.key !== "ArrowUp" && e.key !== "Home" && e.key !== "End") {
        return;
      }
      const items = Array.from(
        menuRef.current.querySelectorAll<HTMLButtonElement>(".ws-ctx-item:not(:disabled)")
      );
      if (items.length === 0) return;
      e.preventDefault();
      const curIdx = items.indexOf(document.activeElement as HTMLButtonElement);
      let nextIdx = 0;
      if (e.key === "ArrowDown") nextIdx = curIdx < 0 ? 0 : (curIdx + 1) % items.length;
      else if (e.key === "ArrowUp")
        nextIdx = curIdx <= 0 ? items.length - 1 : (curIdx - 1) % items.length;
      else if (e.key === "Home") nextIdx = 0;
      else if (e.key === "End") nextIdx = items.length - 1;
      items[nextIdx]?.focus();
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("scroll", close, true);
    window.addEventListener("resize", close);
    window.addEventListener("blur", close);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("scroll", close, true);
      window.removeEventListener("resize", close);
      window.removeEventListener("blur", close);
    };
  }, [ctxMenu]);

  // Codex 新聊天：项目选择器弹窗点击外部（含下方输入框）即时关闭、搜索框自动聚焦
  useEffect(() => {
    if (!projPickerOpen) return;
    setProjHighlightIdx(0);
    const raf = window.requestAnimationFrame(() => {
      projSearchInputRef.current?.focus();
    });
    const onDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (projPopoverRef.current?.contains(target)) return;
      if (projPillBtnRef.current?.contains(target)) return;
      if (heroProjBtnRef.current?.contains(target)) return;
      setProjPickerOpen(false);
    };
    const onBlur = () => setProjPickerOpen(false);
    document.addEventListener("pointerdown", onDown, true);
    window.addEventListener("blur", onBlur);
    return () => {
      window.cancelAnimationFrame(raf);
      document.removeEventListener("pointerdown", onDown, true);
      window.removeEventListener("blur", onBlur);
    };
  }, [projPickerOpen]);

  useEffect(() => {
    if (mainView !== "workspace" || selection?.kind !== "compose") {
      setProjPickerOpen(false);
      setProjPickerQuery("");
    }
  }, [mainView, selection?.kind]);

  const resolveSessionTitle = useCallback(
    (s: LogicalSession): string => {
      for (const sid of s.sids) {
        const custom = customTitles[sid]?.trim();
        if (custom) return custom;
      }
      if (s.webTitle?.trim()) return s.webTitle.trim();
      if (s.rawTitle) return s.rawTitle;
      const timeLabel = formatHHMM(s.startedAt || s.lastSeen);
      return timeLabel ? `会话 ${s.indexInWorkspace} · ${timeLabel}` : `会话 ${s.indexInWorkspace}`;
    },
    [customTitles]
  );

  const isSessionPinned = useCallback(
    (s: LogicalSession): boolean => s.sids.some((sid) => pinnedSet.has(sid)),
    [pinnedSet]
  );

  useEffect(() => {
    if (loading) return;
    if (selection) {
      if (selection.kind === "compose") return;
      if (selection.kind === "workspace") {
        if (selection.id === DEFAULT_WORKSPACE_ID || targets.some((t) => t.id === selection.id)) return;
      }
      if (selection.kind === "session") {
        const matched = logicalSessions.find(
          (s) =>
            s.id === selection.id ||
            s.sids.includes(selection.id) ||
            shortSid(s.id) === selection.id ||
            s.sids.some((sid) => shortSid(sid) === selection.id)
        );
        if (matched) {
          if (matched.id !== selection.id) setSelection({ kind: "session", id: matched.id });
          return;
        }
      }
    }
    if (logicalSessions.length > 0) {
      setSelection({ kind: "session", id: logicalSessions[0].id });
    } else {
      setSelection({ kind: "workspace", id: DEFAULT_WORKSPACE_ID });
    }
  }, [loading, targets, logicalSessions, selection]);

  const togglePinSession = (s: LogicalSession) => {
    setPinnedIds((prev) => {
      const currentlyPinned = s.sids.some((sid) => prev.includes(sid));
      const cleaned = prev.filter((id) => !s.sids.includes(id));
      const next = currentlyPinned ? cleaned : [s.id, ...cleaned];
      saveJsonStorage(PINNED_STORAGE_KEY, next);
      toast(currentlyPinned ? "已取消置顶" : "已置顶会话", "info");
      return next;
    });
  };

  const openRenameSession = (s: LogicalSession) => {
    const existingCustom = s.sids.map((sid) => customTitles[sid]).find((v) => v?.trim()) ?? "";
    setRenameModal({
      open: true,
      session: s,
      value: existingCustom || resolveSessionTitle(s),
    });
  };

  const handleSaveRename = async () => {
    const targetSession = renameModal.session;
    if (!targetSession) return;
    const trimmed = renameModal.value.trim();
    setCustomTitles((prev) => {
      const next = { ...prev };
      for (const sid of targetSession.sids) {
        delete next[sid];
      }
      if (trimmed) {
        next[targetSession.id] = trimmed;
      }
      saveJsonStorage(TITLES_STORAGE_KEY, next);
      return next;
    });
    // 同步持久化到后端主控会话元数据（仅覆盖 mainSids，避免把子代理标记为主会话标题）
    try {
      await Promise.all(
        targetSession.mainSids.map((sid) =>
          apiPost(`/api/sessions/${encodeURIComponent(sid)}/meta`, {
            webTitle: trimmed || null,
          }).catch(() => undefined)
        )
      );
      await loadAll(true);
    } catch {
      // 本地标题已生效，后端忽略非致命错误
    }
    setRenameModal({ open: false, session: null, value: "" });
    toast(trimmed ? "已更新会话名称" : "已恢复默认名称", "success");
  };

  // 打开关联网页会话直达链接弹窗（若尚未关联且剪贴板是 http(s) 链接可便捷填入）
  const openWebLinkModal = async (s: LogicalSession) => {
    let initialUrl = s.webUrl ?? "";
    if (!initialUrl) {
      try {
        const clip = (await navigator.clipboard.readText()).trim();
        if (/^https?:\/\/(gemini\.google\.com|chatgpt\.com|chat\.openai\.com|claude\.ai)\//i.test(clip)) {
          initialUrl = clip;
        }
      } catch {
        // ignore clipboard read permission refusal
      }
    }
    setWebLinkModal({
      open: true,
      session: s,
      webUrl: initialUrl,
      webChatId: s.webChatId ?? "",
      saving: false,
    });
  };

  const handleSaveWebLink = async () => {
    const s = webLinkModal.session;
    if (!s) return;
    setWebLinkModal((prev) => ({ ...prev, saving: true }));
    try {
      const clear = !webLinkModal.webUrl.trim() && !webLinkModal.webChatId.trim();
      await Promise.all(
        s.mainSids.map((sid) =>
          apiPost(`/api/sessions/${encodeURIComponent(sid)}/meta`, {
            ...(clear
              ? { webUrl: null, webChatId: null, webProvider: null }
              : {
                  webUrl: webLinkModal.webUrl.trim() || null,
                  webChatId: webLinkModal.webChatId.trim() || null,
                }),
          }).catch(() => undefined)
        )
      );
      toast(clear ? "已清除网页会话链接" : "已关联网页会话链接", "success");
      setWebLinkModal({ open: false, session: null, webUrl: "", webChatId: "", saving: false });
      await loadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
      setWebLinkModal((prev) => ({ ...prev, saving: false }));
    }
  };

  const filteredSessions = useMemo(() => {
    const q = search.trim().toLowerCase();
    return logicalSessions.filter((s) => {
      if (focusActive && !s.active) return false;
      if (!q) return true;
      const proj = s.targetId ? targetMap.get(s.targetId) : null;
      const wsName = proj ? projectDisplayName(proj) : "默认工作区";
      return (
        resolveSessionTitle(s).toLowerCase().includes(q) ||
        wsName.toLowerCase().includes(q) ||
        (s.webChatId ?? "").toLowerCase().includes(q) ||
        s.sids.some((sid) => sid.toLowerCase().includes(q))
      );
    });
  }, [logicalSessions, focusActive, search, targetMap, resolveSessionTitle]);

  const { pinnedList, sessionsByFolder } = useMemo(() => {
    const pinned: LogicalSession[] = [];
    const byFolder = new Map<string, LogicalSession[]>();

    for (const s of filteredSessions) {
      if (isSessionPinned(s)) {
        pinned.push(s);
      }
      const folderKey = s.targetId && targetMap.has(s.targetId) ? s.targetId : DEFAULT_WORKSPACE_ID;
      const list = byFolder.get(folderKey) ?? [];
      list.push(s);
      byFolder.set(folderKey, list);
    }

    return { pinnedList: pinned, sessionsByFolder: byFolder };
  }, [filteredSessions, isSessionPinned, targetMap]);

  const showDefaultFolder = useMemo(() => {
    const children = sessionsByFolder.get(DEFAULT_WORKSPACE_ID) ?? [];
    if (focusActive) return children.length > 0;
    const q = search.trim().toLowerCase();
    if (!q) return true;
    return "默认工作区".includes(q) || formatPath(defaultRoot).toLowerCase().includes(q) || children.length > 0;
  }, [sessionsByFolder, focusActive, search, defaultRoot]);

  const visibleProjects = useMemo(() => {
    const q = search.trim().toLowerCase();
    return targets.filter((t) => {
      const children = sessionsByFolder.get(t.id) ?? [];
      if (focusActive) return children.length > 0;
      if (!q) return true;
      return (
        projectDisplayName(t).toLowerCase().includes(q) ||
        t.id.toLowerCase().includes(q) ||
        formatPath(t.path).toLowerCase().includes(q) ||
        children.length > 0
      );
    });
  }, [targets, sessionsByFolder, focusActive, search]);

  const selectedWorkspaceProject = useMemo(() => {
    if (selection?.kind === "workspace") {
      return selection.id === DEFAULT_WORKSPACE_ID ? null : targetMap.get(selection.id) ?? null;
    }
    if (selection?.kind === "compose" && selection.targetId) {
      return targetMap.get(selection.targetId) ?? null;
    }
    if (selectedSession?.targetId) {
      return targetMap.get(selectedSession.targetId) ?? null;
    }
    return null;
  }, [selection, selectedSession, targetMap]);

  // 浏览器 History API 双向路由同步（前进 / 后退 / F5 刷新 / 地址栏语义路径）
  const skipNextHistoryPushRef = useRef(false);

  useEffect(() => {
    const onPopState = () => {
      const parsed = parseRouteFromPathname(window.location.pathname);
      skipNextHistoryPushRef.current = true;
      setMainView(parsed.mainView);
      setSettingsTab(parsed.settingsTab);
      setInspectorTab(parsed.inspectorTab);
      if (parsed.selection !== null) {
        setSelection(parsed.selection);
      }
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);

  useEffect(() => {
    const nextPath = buildPathnameFromState({
      mainView,
      settingsTab,
      inspectorTab,
      selection,
      resolvedSessionId: selectedSession?.id ?? null,
    });
    if (!nextPath) return;

    if (skipNextHistoryPushRef.current) {
      skipNextHistoryPushRef.current = false;
      if (window.location.pathname !== nextPath) {
        window.history.replaceState(null, "", nextPath);
      }
      return;
    }

    const curPath = window.location.pathname;
    if (curPath === nextPath) return;

    if (curPath === "/" || curPath === "/index.html" || curPath === "/settings") {
      window.history.replaceState(null, "", nextPath);
    } else {
      window.history.pushState(null, "", nextPath);
    }
  }, [mainView, settingsTab, inspectorTab, selection, selectedSession?.id]);

  useEffect(() => {
    if (mainView === "jobs") {
      document.title =
        globalRunningJobs.length > 0
          ? `(${globalRunningJobs.length}) 后台进程 · Nexus`
          : "后台进程 · Nexus";
    } else if (mainView === "dashboard") {
      document.title = "仪表盘 · Nexus";
    } else if (mainView === "settings") {
      const tabLabel = SETTINGS_TABS.find((t) => t.value === settingsTab)?.label ?? "系统设置";
      document.title = `${tabLabel} · Nexus`;
    } else if (selection?.kind === "compose") {
      document.title = "新聊天 · Nexus";
    } else if (selectedSession) {
      document.title = `${resolveSessionTitle(selectedSession)} · Nexus`;
    } else if (selectedWorkspaceProject) {
      document.title = `${projectDisplayName(selectedWorkspaceProject)} · Nexus`;
    } else {
      document.title = "默认工作区 · Nexus";
    }
  }, [
    mainView,
    settingsTab,
    selection?.kind,
    selectedSession,
    selectedWorkspaceProject,
    resolveSessionTitle,
    globalRunningJobs.length,
  ]);

  const effectiveAgentFilter: AgentLaneFilter = useMemo(() => {
    if (!selectedSession || agentFilter === "ALL" || agentFilter === "MAIN") {
      return agentFilter;
    }
    return selectedSession.subagents.some((sa) => sa.sessionId === agentFilter)
      ? agentFilter
      : "ALL";
  }, [selectedSession, agentFilter]);

  const subagentLookup = useMemo(() => {
    const map = new Map<string, { sa: SubagentMember; parent: LogicalSession }>();
    for (const s of logicalSessions) {
      for (const sa of s.subagents) {
        map.set(sa.sessionId, { sa, parent: s });
        map.set(sa.shortId, { sa, parent: s });
      }
    }
    return map;
  }, [logicalSessions]);

  const computeJobLiveElapsedMs = useCallback(
    (job: BackgroundJobItem): number => {
      if (job.status !== "running") return job.elapsedMs;
      return job.elapsedMs + Math.max(0, nowTick - jobsFetchedAt);
    },
    [nowTick, jobsFetchedAt]
  );

  const computeSubagentElapsedMs = useCallback(
    (sa: SubagentMember): number => {
      const start = sa.createdAt || sa.lastSeen;
      if (!start) return 0;
      if (sa.active) return Math.max(0, nowTick - start);
      return Math.max(0, (sa.lastSeen || start) - start);
    },
    [nowTick]
  );

  const longestGlobalRunningMs = useMemo(() => {
    if (globalRunningJobs.length === 0) return 0;
    return Math.max(...globalRunningJobs.map(computeJobLiveElapsedMs));
  }, [globalRunningJobs, computeJobLiveElapsedMs]);

  const resolveSubagentDisplay = useCallback(
    (sa: SubagentMember): { roleLabel: string; actionHint: string; hasRunningJob: boolean } => {
      const runningJob = bgJobs.find(
        (j) =>
          j.status === "running" &&
          j.sessionId &&
          (j.sessionId === sa.sessionId || shortSid(j.sessionId) === sa.shortId)
      );
      const saCalls = toolCalls.filter(
        (c) => c.sessionId === sa.sessionId || c.sid === sa.shortId || shortSid(c.sessionId) === sa.shortId
      );
      let roleLabel = sa.agentRole?.trim() ?? "";
      if (!roleLabel) {
        const firstWorkCall = saCalls.find((c) => c.tool !== "target_bind") ?? saCalls[0];
        if (firstWorkCall) {
          const argBrief = summarizeToolArgs(firstWorkCall.tool, firstWorkCall.args);
          const concise = argBrief.length > 18 ? `${argBrief.slice(0, 18)}…` : argBrief;
          roleLabel = `${firstWorkCall.tool} ${concise}`.trim();
        } else {
          roleLabel = `子代理 #${sa.index}`;
        }
      }
      let actionHint = "";
      if (runningJob) {
        actionHint = `后台: ${runningJob.commandSummary}`;
      } else {
        const runningCall = [...saCalls].reverse().find((c) => c.status === "running");
        const latestCall = runningCall ?? saCalls[saCalls.length - 1];
        if (latestCall) {
          actionHint = `${latestCall.status === "running" ? "执行中: " : ""}${latestCall.tool} ${summarizeToolArgs(latestCall.tool, latestCall.args)}`;
        }
      }
      return { roleLabel, actionHint, hasRunningJob: Boolean(runningJob) };
    },
    [bgJobs, toolCalls]
  );

  const matchesSelectedAgentLane = useCallback(
    (rawSid?: string | null): boolean => {
      if (!selectedSession || effectiveAgentFilter === "ALL") return true;
      if (!rawSid) return effectiveAgentFilter === "MAIN";
      const sShort = shortSid(rawSid);
      if (effectiveAgentFilter === "MAIN") {
        return selectedSession.mainSids.some(
          (msid) => msid === rawSid || shortSid(msid) === sShort
        );
      }
      return rawSid === effectiveAgentFilter || sShort === shortSid(effectiveAgentFilter);
    },
    [selectedSession, effectiveAgentFilter]
  );

  const sessionAllJobs = useMemo(() => {
    if (!selectedSession) return [];
    const sidSet = new Set(selectedSession.sids);
    const shortSet = new Set(selectedSession.sids.map(shortSid));
    return bgJobs.filter((j) => {
      if (j.sessionId) {
        return sidSet.has(j.sessionId) || shortSet.has(shortSid(j.sessionId));
      }
      if (selectedSession.targetId) {
        return j.targetId === selectedSession.targetId || j.scope === selectedSession.targetId;
      }
      return !j.targetId;
    });
  }, [bgJobs, selectedSession]);

  const sessionRunningJobs = useMemo(
    () => sessionAllJobs.filter((j) => j.status === "running"),
    [sessionAllJobs]
  );

  const filterJobByKeyword = useCallback(
    (list: BackgroundJobItem[]): BackgroundJobItem[] => {
      const kw = logFilter.trim().toLowerCase();
      if (!kw) return list;
      return list.filter(
        (j) =>
          j.commandSummary.toLowerCase().includes(kw) ||
          j.jobId.toLowerCase().includes(kw) ||
          j.nodeId.toLowerCase().includes(kw) ||
          (j.nodeLabel ?? "").toLowerCase().includes(kw) ||
          (j.cwd ?? "").toLowerCase().includes(kw) ||
          String(j.pid ?? "").includes(kw)
      );
    },
    [logFilter]
  );

  const sessionLaneJobs = useMemo(
    () => sessionAllJobs.filter((j) => matchesSelectedAgentLane(j.sessionId)),
    [sessionAllJobs, matchesSelectedAgentLane]
  );

  const [jobsStatusFilter, setJobsStatusFilter] = useState<"all" | "running">("all");
  const [jobsSearchQuery, setJobsSearchQuery] = useState("");

  const visibleInspectorJobs = useMemo(() => {
    const base = jobsScope === "global" ? bgJobs : sessionLaneJobs;
    return filterJobByKeyword(base);
  }, [jobsScope, bgJobs, sessionLaneJobs, filterJobByKeyword]);

  const visibleGlobalStageJobs = useMemo(() => {
    const base =
      jobsStatusFilter === "running"
        ? bgJobs.filter((j) => (jobStreams[j.jobId]?.status ?? j.status) === "running")
        : bgJobs;
    const kw = jobsSearchQuery.trim().toLowerCase();
    if (!kw) return base;
    return base.filter(
      (j) =>
        j.commandSummary.toLowerCase().includes(kw) ||
        j.jobId.toLowerCase().includes(kw) ||
        j.nodeId.toLowerCase().includes(kw) ||
        (j.nodeLabel ?? "").toLowerCase().includes(kw) ||
        (j.targetLabel ?? "").toLowerCase().includes(kw) ||
        (j.cwd ?? "").toLowerCase().includes(kw) ||
        String(j.pid ?? "").includes(kw)
    );
  }, [bgJobs, jobStreams, jobsStatusFilter, jobsSearchQuery]);

  const jumpToRunningJobs = useCallback(
    (preferGlobalStage = false) => {
      const targetJob = sessionRunningJobs[0] ?? globalRunningJobs[0] ?? bgJobs[0];
      if (targetJob) {
        setExpandedJobs((prev) => ({ ...prev, [targetJob.jobId]: true }));
        const existing = jobStreamsRef.current[targetJob.jobId];
        void pullJobOutput(targetJob.jobId, existing ? existing.nextOffset : 0);
      }
      if (preferGlobalStage || !selectedSession) {
        if (targetJob?.sessionId && !preferGlobalStage) {
          const owner = logicalSessions.find((s) =>
            s.sids.some(
              (sid) =>
                sid === targetJob.sessionId ||
                shortSid(sid) === shortSid(targetJob.sessionId ?? "")
            )
          );
          if (owner) {
            setMainView("workspace");
            setSelection({ kind: "session", id: owner.id });
            setJobsScope("session");
            setInspectorTab("jobs");
            return;
          }
        }
        setMainView("jobs");
        return;
      }
      setMainView("workspace");
      if (sessionRunningJobs.length === 0 && globalRunningJobs.length > 0) {
        setJobsScope("global");
      } else {
        setJobsScope("session");
      }
      setInspectorTab("jobs");
    },
    [sessionRunningJobs, globalRunningJobs, bgJobs, selectedSession, logicalSessions, pullJobOutput]
  );

  // 当前会话结构化工具调用列表（切换会话瞬间立即按当前会话 sids 过滤，杜绝异步拉取期间闪现上一会话残留卡片）
  const visibleToolCalls = useMemo(() => {
    if (!selectedSession) return [];
    const kw = logFilter.trim().toLowerCase();
    const ownedFullSids = new Set(selectedSession.sids);
    const ownedShortSids = new Set(selectedSession.sids.map((sid) => shortSid(sid)));
    let list = toolCalls.filter(
      (c) =>
        ownedFullSids.has(c.sessionId) ||
        ownedFullSids.has(c.sid) ||
        ownedShortSids.has(shortSid(c.sessionId)) ||
        ownedShortSids.has(shortSid(c.sid))
    );

    if (list.length === 0 && logsText) {
      // 从历史文本日志兜底合成工具调用卡片
      const prefixes = new Set(selectedSession.sids.map((sid) => shortSid(sid)));
      const fallback: ToolCallRecord[] = [];
      logsText.split(/\r?\n/).forEach((line, i) => {
        const m = LOG_LINE_RE.exec(line);
        if (!m) return;
        const [, iso, , evt, tail = ""] = m;
        if (evt !== "tool.ok" && evt !== "tool.err") return;
        const sidMatch = /(?:^|\s)sid=([^\s]+)/.exec(tail)?.[1] ?? "";
        if (!prefixes.has(sidMatch)) return;
        const toolName = /(?:^|\s)tool=([^\s]+)/.exec(tail)?.[1] ?? "tool";
        const msNum = Number(/(?:^|\s)ms=(\d+)/.exec(tail)?.[1] ?? "0");
        const endedAt = Date.parse(iso) || 0;
        const argsObj: Record<string, string> = {};
        KV_TOKEN_RE.lastIndex = 0;
        let km: RegExpExecArray | null;
        while ((km = KV_TOKEN_RE.exec(tail)) !== null) {
          const [, k, v] = km;
          if (k !== "sid" && k !== "tool" && k !== "ms") {
            argsObj[k] = v.replace(/^"|"$/g, "");
          }
        }
        fallback.push({
          id: `log-tc-${i}`,
          sessionId: sidMatch,
          sid: sidMatch,
          tool: toolName,
          source: "builtin",
          status: evt === "tool.err" ? "error" : "ok",
          startedAt: endedAt > msNum ? endedAt - msNum : endedAt,
          endedAt,
          durationMs: msNum,
          args: JSON.stringify(argsObj, null, 2),
          resultPreview: evt === "tool.err" ? argsObj.err || tail : tail,
          isError: evt === "tool.err",
        });
      });
      list = fallback;
    }

    const laneFiltered = list.filter((c) => matchesSelectedAgentLane(c.sessionId || c.sid));

    const filtered = kw
      ? laneFiltered.filter(
          (c) =>
            c.tool.toLowerCase().includes(kw) ||
            c.args.toLowerCase().includes(kw) ||
            (c.resultPreview ?? "").toLowerCase().includes(kw)
        )
      : laneFiltered;

    return [...filtered].sort((a, b) => a.startedAt - b.startedAt);
  }, [toolCalls, logFilter, selectedSession, logsText, matchesSelectedAgentLane]);

  // 当前会话结构化终端日志行（短时间 + 等级颜色 + 补齐 tool.start 实现工具调用有始有终）
  const structuredTerminalRows = useMemo(() => {
    if (!selectedSession) return [];
    const kw = logFilter.trim().toLowerCase();
    const activeLaneSids =
      effectiveAgentFilter === "ALL"
        ? selectedSession.sids
        : effectiveAgentFilter === "MAIN"
          ? selectedSession.mainSids
          : [effectiveAgentFilter];
    const prefixes = activeLaneSids.map((sid) => shortSid(sid));
    const fullIds = activeLaneSids;

    const rawLines = logsText ? logsText.split(/\r?\n/) : [];
    const matchedRows: StructuredLogRow[] = [];
    let hasNativeToolStart = false;

    rawLines.forEach((line, idx) => {
      if (!line.trim()) return;
      const belongs =
        prefixes.some((p) => p && line.includes(`sid=${p}`)) ||
        fullIds.some((id) => id && line.includes(id));
      if (!belongs) return;
      const parsed = parseRawLogLine(line, idx);
      if (parsed.event === "tool.start") hasNativeToolStart = true;
      matchedRows.push(parsed);
    });

    // 若默认 info 级别未输出 tool.start，则从 ToolCallStore 补齐 ▶ tool.start 行，让终端日志有始有终
    if (!hasNativeToolStart && toolCalls.length > 0) {
      for (const tc of toolCalls) {
        if (!matchesSelectedAgentLane(tc.sessionId || tc.sid)) continue;
        const d = new Date(tc.startedAt);
        const iso = Number.isNaN(d.getTime()) ? "" : d.toISOString();
        const shortSummary = summarizeToolArgs(tc.tool, tc.args).slice(0, 100);
        matchedRows.push({
          key: `synth-start-${tc.id}`,
          tsMs: tc.startedAt,
          fullTimestamp: iso ? `${d.toLocaleDateString()} ${d.toTimeString().slice(0, 8)} (${iso})` : "",
          shortTime: formatHHMMSS(tc.startedAt),
          level: "INFO",
          event: "tool.start",
          rest: `sid=${tc.sid} tool=${tc.tool}${shortSummary ? ` target="${shortSummary.replace(/"/g, "'")}"` : ""}`,
        });
      }
      matchedRows.sort((a, b) => a.tsMs - b.tsMs);
    }

    return matchedRows.filter((row) => {
      if (levelFilter !== "ALL" && row.level !== levelFilter) return false;
      if (kw && !`${row.shortTime} ${row.level} ${row.event} ${row.rest}`.toLowerCase().includes(kw)) {
        return false;
      }
      return true;
    });
  }, [
    logsText,
    logFilter,
    levelFilter,
    selectedSession,
    toolCalls,
    effectiveAgentFilter,
    matchesSelectedAgentLane,
  ]);

  // 自动滚动到最新（首次打开、切换会话/Tab、或未受鼠标参与且处于贴底状态时；后台进程按运行中置顶，无需外层贴底）
  useLayoutEffect(() => {
    if (inspectorTab === "jobs" || mainView === "jobs") return;
    const el = termViewportRef.current;
    if (!el) return;
    if (forceScrollBottomRef.current || (pinnedToBottom && !mouseEngaged)) {
      el.scrollTop = el.scrollHeight;
      forceScrollBottomRef.current = false;
    }
  }, [
    visibleToolCalls,
    structuredTerminalRows,
    inspectorTab,
    mainView,
    selectedSession?.id,
    pinnedToBottom,
    mouseEngaged,
  ]);

  const handleTerminalScroll = useCallback((e: React.UIEvent<HTMLDivElement>) => {
    const el = e.currentTarget;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    setPinnedToBottom(distFromBottom <= 24);
  }, []);

  const handleTerminalWheel = useCallback((e: React.WheelEvent<HTMLDivElement>) => {
    if (e.deltaY < 0) {
      setPinnedToBottom(false);
    }
  }, []);

  const scrollToLatest = useCallback(() => {
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
    const el = termViewportRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, []);

  const copyText = async (text: string, msg: string, inlineKey?: string) => {
    if (!text) {
      toast("暂无可复制的内容", "error");
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
      if (inlineKey) {
        setCopiedKey(inlineKey);
        if (copiedTimerRef.current) window.clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = window.setTimeout(() => setCopiedKey(null), 1500);
      }
      toast(msg, "success");
    } catch {
      toast("复制失败，请检查剪贴板权限", "error");
    }
  };

  // 纯跳转进入新建会话视图（严禁点击导航时自动写入剪贴板！）
  const openNewChatView = (proj: TargetItem | null) => {
    setComposeCopied(false);
    setProjPickerOpen(false);
    setProjPickerQuery("");
    setMainView("workspace");
    setSelection({ kind: "compose", targetId: proj ? proj.id : null });
  };

  const openContextMenu = (e: React.MouseEvent, menu: NonNullable<ContextMenuState>) => {
    e.preventDefault();
    e.stopPropagation();
    setClampedPos(null);
    setCtxMenu({ ...menu, x: e.clientX, y: e.clientY });
  };

  const openAnchorMenu = (e: React.MouseEvent<HTMLButtonElement>, menu: NonNullable<ContextMenuState>) => {
    e.preventDefault();
    e.stopPropagation();
    if (menu.menuKey && ctxMenu?.menuKey === menu.menuKey) {
      setCtxMenu(null);
      return;
    }
    const rect = e.currentTarget.getBoundingClientRect();
    setClampedPos(null);
    setCtxMenu({ ...menu, x: rect.left, y: rect.bottom + 4 });
  };

  const pickDirectory = async () => {
    if (projectModal.nodeId !== "local") {
      const remote = nodeMap.get(projectModal.nodeId);
      if (remote && !remote.online) {
        toast(`远端节点「${remote.label || remote.id}」当前离线，无法浏览目录（可手动填写绝对路径）`, "error");
        return;
      }
      setRemoteBrowseOpen(true);
      return;
    }
    try {
      const res = await apiPost<{ path?: string; cancelled?: boolean }>("/api/browse", {});
      if (res.path) {
        const normalized = formatPath(res.path);
        setProjectModal((prev) => ({
          ...prev,
          path: normalized,
          label: prev.label.trim() ? prev.label : inferProjectName(normalized),
        }));
      }
    } catch {
      // 无头服务端（如 Linux VPS）不支持系统原生文件框，自动平滑回退到内嵌目录树浏览器
      setRemoteBrowseOpen(true);
    }
  };

  const openCreateProject = () => {
    setProjectModal({ open: true, editingId: null, nodeId: "local", path: "", label: "", saving: false });
  };

  const openEditProject = (t: TargetItem) => {
    setProjectModal({
      open: true,
      editingId: t.id,
      nodeId: t.nodeId || "local",
      path: formatPath(t.path),
      label: t.label ?? "",
      saving: false,
    });
  };

  const handleSaveProject = async () => {
    const p = projectModal.path.trim();
    if (!p) {
      toast("请先选择或填写目录路径", "error");
      return;
    }
    const inferredLabel = projectModal.label.trim() || inferProjectName(p);
    const id = projectModal.editingId ?? generateProjectId(new Set(targets.map((t) => t.id)));
    const stayInCompose = mainView === "workspace" && selection?.kind === "compose";

    setProjectModal((prev) => ({ ...prev, saving: true }));
    try {
      await apiPost("/api/targets", {
        id,
        path: p,
        label: inferredLabel || undefined,
        nodeId: projectModal.nodeId || "local",
      });
      toast(projectModal.editingId ? "已更新项目" : `已创建项目「${inferredLabel || id}」`, "success");
      setProjectModal({ open: false, editingId: null, nodeId: "local", path: "", label: "", saving: false });
      await loadAll(true);
      setMainView("workspace");
      setComposeCopied(false);
      setSelection(stayInCompose ? { kind: "compose", targetId: id } : { kind: "workspace", id });
    } catch (err) {
      toast((err as Error).message, "error");
      setProjectModal((prev) => ({ ...prev, saving: false }));
    }
  };

  const handleDeleteProject = async () => {
    if (!deleteConfirm) return;
    const deleting = deleteConfirm;
    setDeleteConfirm(null);
    try {
      await apiDelete(`/api/targets/${encodeURIComponent(deleting.id)}`);
      toast(`已删除项目「${projectDisplayName(deleting)}」`, "success");
      if (selection?.kind === "workspace" && selection.id === deleting.id) {
        setSelection({ kind: "workspace", id: DEFAULT_WORKSPACE_ID });
      } else if (selection?.kind === "compose" && selection.targetId === deleting.id) {
        setSelection({ kind: "compose", targetId: null });
      }
      await loadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handleArchiveSession = async (s: LogicalSession) => {
    setBusySid(s.id);
    try {
      await Promise.all(
        s.sids.map((sid) => apiDelete(`/api/sessions/${encodeURIComponent(sid)}`).catch(() => undefined))
      );
      toast("已归档并断开会话", "success");
      if (selection?.kind === "session" && selection.id === s.id) {
        setSelection(null);
      }
      await loadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusySid(null);
    }
  };

  const handlePruneDormant = async () => {
    setPruning(true);
    try {
      const res = await apiPost<{ pruned?: number }>("/api/sessions/prune", {});
      toast(`已清理 ${res.pruned ?? 0} 条休眠连接`, "success");
      await loadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setPruning(false);
    }
  };

  const resolveSessionWorkspacePath = useCallback(
    (s: LogicalSession): string => {
      const proj = s.targetId ? targetMap.get(s.targetId) : null;
      return formatPath(proj ? proj.path : defaultRoot);
    },
    [targetMap, defaultRoot]
  );

  const pickerProjects = useMemo(() => {
    const q = projPickerQuery.trim().toLowerCase();
    if (!q) return targets;
    return targets.filter(
      (t) =>
        projectDisplayName(t).toLowerCase().includes(q) ||
        t.id.toLowerCase().includes(q) ||
        formatPath(t.path).toLowerCase().includes(q)
    );
  }, [targets, projPickerQuery]);

  const dormantRawCount = useMemo(
    () => rawSessions.filter((s) => !s.active).length,
    [rawSessions]
  );
  const inferredModalPlaceholder = inferProjectName(projectModal.path) || "留空则自动使用目录名";

  const execOk = status?.executor?.ok !== false && status?.executor?.state !== "offline";
  const svcRunning = status?.service?.state === "running";
  const healthy = execOk && svcRunning;
  const themeLabel =
    themeMode === "light" ? "浅色外观" : themeMode === "dark" ? "深色外观" : "跟随系统外观";
  const themeShortLabel =
    themeMode === "light" ? "浅色" : themeMode === "dark" ? "深色" : "自动";

  const renderSessionRow = (s: LogicalSession, mode: "standalone" | "child") => {
    const isSelected = mainView === "workspace" && selectedSession?.id === s.id;
    const isMainLaneSelected = isSelected && (effectiveAgentFilter === "ALL" || effectiveAgentFilter === "MAIN");
    const clusterCollapseKey = `${s.targetId ?? DEFAULT_WORKSPACE_ID}#${s.indexInWorkspace}`;
    const menuKey = `sess-${mode}-${s.id}`;
    const isMenuOpen = ctxMenu?.menuKey === menuKey;
    const pinned = isSessionPinned(s);
    const title = resolveSessionTitle(s);
    const subCount = s.subagents.length;
    const activeSubCount = s.subagents.filter((sa) => sa.active).length;
    const explicitCollapsed =
      collapsedSubTrees[s.id] ??
      s.sids.map((sid) => collapsedSubTrees[sid]).find((v): v is boolean => v !== undefined) ??
      collapsedSubTrees[clusterCollapseKey];
    const subTreeOpen =
      subCount > 0 &&
      (explicitCollapsed !== undefined ? !explicitCollapsed : isSelected || activeSubCount > 0);

    const toggleSubTree = () => {
      const nextCollapsed = subTreeOpen;
      setCollapsedSubTrees((prev) => {
        const next = { ...prev, [s.id]: nextCollapsed, [clusterCollapseKey]: nextCollapsed };
        for (const sid of s.sids) {
          next[sid] = nextCollapsed;
        }
        return next;
      });
    };

    const selectMainSession = () => {
      setMainView("workspace");
      setSelection({ kind: "session", id: s.id });
      setAgentFilter("ALL");
    };

    return (
      <div key={menuKey} className="ws-sess-group">
        <div
          role="button"
          tabIndex={0}
          className={[
            "ws-row",
            mode === "child" ? "ws-row--child" : "",
            subCount > 0 ? "has-sub-pill" : "",
            s.active ? "is-live" : "is-dormant",
            isMainLaneSelected ? "is-selected" : "",
            isSelected && !isMainLaneSelected ? "is-parent-active" : "",
            isMenuOpen ? "is-menu-open" : "",
          ]
            .filter(Boolean)
            .join(" ")}
          onClick={selectMainSession}
          onKeyDown={(e) => {
            if (e.target !== e.currentTarget) return;
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              selectMainSession();
            }
          }}
          onContextMenu={(e) => openContextMenu(e, { x: 0, y: 0, menuKey, kind: "session", session: s })}
        >
          {mode === "standalone" && <IconMessage size={17} className="ws-row__icon" />}
          {s.active && (
            <span
              className={`ws-sess-live-dot ${mode === "standalone" ? "is-inline" : ""}`}
              title="活跃会话"
              aria-hidden="true"
            />
          )}
          <span className="ws-row__text" title={title}>
            {title}
          </span>
          {pinned && (
            <span className="ws-sess-pin-mark" title="已置顶" aria-hidden="true">
              <IconPin size={12} />
            </span>
          )}
          <div className="ws-row__actions">
            <button
              type="button"
              className="ws-row__act"
              title="更多操作"
              onClick={(e) =>
                openAnchorMenu(e, { x: 0, y: 0, menuKey, kind: "session", session: s })
              }
            >
              <IconMoreHorizontal size={15} />
            </button>
          </div>
          {subCount > 0 && (
            <button
              type="button"
              aria-expanded={subTreeOpen}
              className={[
                "ws-sub-pill",
                activeSubCount > 0 ? "is-active" : "",
                subTreeOpen ? "is-open" : "",
              ]
                .filter(Boolean)
                .join(" ")}
              title={
                activeSubCount > 0
                  ? `${activeSubCount} 个子代理正在并行运行（共 ${subCount} 个，点击${subTreeOpen ? "收起" : "展开"}）`
                  : `共 ${subCount} 个子代理记录（点击${subTreeOpen ? "收起" : "展开"}）`
              }
              onClick={(e) => {
                e.preventDefault();
                e.stopPropagation();
                toggleSubTree();
              }}
            >
              <IconSubagent size={12} />
              <span>{activeSubCount > 0 ? `${activeSubCount}/${subCount}` : subCount}</span>
              <IconChevronDown size={10} className="ws-sub-pill__chev" />
            </button>
          )}
        </div>

        {subCount > 0 && (
          <Collapse open={subTreeOpen} unmountOnExit={false}>
            <div className={`ws-subagent-tree ${mode === "child" ? "is-nested" : ""}`}>
              {s.subagents.map((sa) => {
                const isSubSelected = isSelected && effectiveAgentFilter === sa.sessionId;
                const { roleLabel, actionHint, hasRunningJob } = resolveSubagentDisplay(sa);
                const elapsed = formatLiveElapsed(computeSubagentElapsedMs(sa), true);

                return (
                  <button
                    key={sa.sessionId}
                    type="button"
                    className={`ws-subagent-row ${isSubSelected ? "is-selected" : ""}`}
                    title={
                      actionHint
                        ? `子代理 #${sa.index} (${sa.shortId}) · ${roleLabel}\n${actionHint}`
                        : `子代理 #${sa.index} (${sa.shortId}) · ${roleLabel}`
                    }
                    onClick={() => {
                      setMainView("workspace");
                      setSelection({ kind: "session", id: s.id });
                      setAgentFilter(sa.sessionId);
                      if (hasRunningJob) {
                        setJobsScope("session");
                        setInspectorTab("jobs");
                      } else if (inspectorTab === "jobs" && !hasRunningJob) {
                        setInspectorTab("tools");
                      }
                    }}
                  >
                    <span
                      className={`ws-subagent-dot hue-${sa.colorIndex} ${sa.active ? "is-active" : ""}`}
                    />
                    <span className="ws-subagent-row__name">{roleLabel}</span>
                    <span className="ws-subagent-row__time">{elapsed}</span>
                  </button>
                );
              })}
            </div>
          </Collapse>
        )}
      </div>
    );
  };

  const renderJobsFeed = (
    jobs: BackgroundJobItem[],
    emptyHint: React.ReactNode,
    showProjectBadge: boolean
  ) => {
    if (jobs.length === 0) {
      return <div className="ws-term-empty">{emptyHint}</div>;
    }

    return (
      <div className="ws-tool-feed ws-jobs-feed">
        {jobs.map((job) => {
          const isOpen = !!expandedJobs[job.jobId];
          const stream = jobStreams[job.jobId];
          const effStatus = stream?.status === "exited" ? "exited" : job.status;
          const isRunning = effStatus === "running";
          const effExitCode = stream?.exitCode !== undefined ? stream.exitCode : job.exitCode;
          const effReason =
            stream?.terminatedReason !== undefined
              ? stream.terminatedReason
              : job.terminatedReason;
          const isKilled = effReason === "killed";
          const isErr =
            !isRunning &&
            (isKilled || (effExitCode !== null && effExitCode !== undefined && effExitCode !== 0) || Boolean(effReason && effExitCode === null));
          const liveMs = computeJobLiveElapsedMs(job);
          const timerLabel = formatLiveElapsed(liveMs, isRunning);
          const subMatch = job.sessionId ? subagentLookup.get(job.sessionId) ?? subagentLookup.get(shortSid(job.sessionId)) : undefined;
          const subDisplay = subMatch ? resolveSubagentDisplay(subMatch.sa) : null;
          const nodeTag =
            job.nodeId === "local" ? "local" : job.nodeLabel || job.nodeId;
          const totalBytes = stream ? Math.max(stream.totalBytes, job.totalBytes) : job.totalBytes;
          const killing = Boolean(killingJobs[job.jobId]);

          return (
            <div
              key={job.jobId}
              className={[
                "ws-tool-card",
                "ws-job-card",
                isRunning ? "is-running" : "",
                isErr ? "is-error" : "",
              ]
                .filter(Boolean)
                .join(" ")}
            >
              <div
                role="button"
                tabIndex={0}
                className="ws-tool-card__head ws-job-card__head"
                onClick={() => toggleJobExpand(job)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    toggleJobExpand(job);
                  }
                }}
              >
                <span
                  className={`ws-tool-status ${
                    isRunning ? "is-running" : isErr ? "is-error" : "is-ok"
                  }`}
                >
                  {isRunning ? "●" : isErr ? "✕" : "✓"}
                </span>

                <span className="ws-job-id-chip">{job.jobId}</span>

                <span className="ws-tool-summary ws-job-cmd" title={job.commandSummary}>
                  {job.commandSummary || "(后台命令)"}
                </span>

                <span className="ws-tool-meta ws-job-meta">
                  {subMatch && subDisplay && (
                    <span
                      className={`ws-agent-tag hue-${subMatch.sa.colorIndex}`}
                      title={`由子代理 #${subMatch.sa.index} (${subMatch.sa.shortId}) 启动`}
                    >
                      子代理 #{subMatch.sa.index} · {subDisplay.roleLabel}
                    </span>
                  )}

                  {showProjectBadge && (job.targetLabel || job.targetId) && (
                    <span className="ws-job-badge">
                      {job.targetLabel || job.targetId}
                    </span>
                  )}

                  <span className="ws-job-badge is-origin">
                    {job.origin === "promoted_bash" ? "超时转后台" : "后台任务"}
                  </span>

                  <span className="ws-job-badge">
                    {nodeTag}
                    {job.pid ? ` · PID ${job.pid}` : ""}
                  </span>

                  {!isRunning && (
                    <span
                      className={`ws-job-exit ${
                        isKilled ? "is-warn" : isErr ? "is-err" : "is-ok"
                      }`}
                    >
                      {isKilled
                        ? "已终止"
                        : effExitCode !== null && effExitCode !== undefined
                          ? `exit ${effExitCode}`
                          : effReason || "已退出"}
                    </span>
                  )}

                  <span className={`ws-job-timer ${isRunning ? "is-running" : ""}`}>
                    {timerLabel}
                  </span>

                  {isRunning && (
                    <button
                      type="button"
                      className="ws-job-kill-btn"
                      disabled={killing}
                      title="终止该后台进程及其派生子进程树"
                      onClick={(e) => {
                        void handleKillJob(job, e);
                      }}
                    >
                      <IconStop size={12} />
                      <span>{killing ? "终止中…" : "终止"}</span>
                    </button>
                  )}

                  <span className={`ws-tool-chev ${isOpen ? "is-open" : ""}`}>
                    <IconChevronDown size={14} />
                  </span>
                </span>
              </div>

              <Collapse open={isOpen}>
                <div className="ws-tool-card__body ws-job-drawer">
                  <div className="ws-job-drawer__bar">
                    <div className="ws-tool-timeline">
                      {job.startedAtMs ? (
                        <span>▶ 启动 {formatHHMMSS(job.startedAtMs)}</span>
                      ) : null}
                      {job.cwd && <span>· 目录 {formatPath(job.cwd)}</span>}
                      <span>· 输出 {formatByteSize(totalBytes)}</span>
                      {stream?.spillCapped && (
                        <span className="ws-job-capped">· 已达 10 MB 落盘上限</span>
                      )}
                    </div>

                    <div className="ws-job-drawer__acts">
                      {stream && !stream.followBottom && (
                        <button
                          type="button"
                          className="ws-tool-pane__copy is-accent"
                          onClick={() => {
                            setJobStreams((prev) =>
                              prev[job.jobId]
                                ? {
                                    ...prev,
                                    [job.jobId]: { ...prev[job.jobId], followBottom: true },
                                  }
                                : prev
                            );
                            const pre = jobPreRefs.current[job.jobId];
                            if (pre) pre.scrollTop = pre.scrollHeight;
                          }}
                        >
                          <IconChevronDown size={12} />
                          贴底跟随
                        </button>
                      )}
                      <button
                        type="button"
                        className="ws-tool-pane__copy"
                        disabled={Boolean(stream?.loading)}
                        onClick={() => {
                          void pullJobOutput(job.jobId, stream?.nextOffset ?? 0);
                        }}
                      >
                        <IconRefresh size={12} className={stream?.loading ? "is-spinning" : ""} />
                        刷新
                      </button>
                      {stream?.text && (
                        <button
                          type="button"
                          className={`ws-tool-pane__copy ${copiedKey === `job-${job.jobId}` ? "is-copied" : ""}`.trim()}
                          onClick={() =>
                            void copyText(stream.text, "已复制进程详情日志", `job-${job.jobId}`)
                          }
                        >
                          {copiedKey === `job-${job.jobId}` ? (
                            <IconCheck size={12} />
                          ) : (
                            <IconCopy size={12} />
                          )}
                          {copiedKey === `job-${job.jobId}` ? "已复制" : "复制日志"}
                        </button>
                      )}
                    </div>
                  </div>

                  <pre
                    ref={(el) => {
                      jobPreRefs.current[job.jobId] = el;
                    }}
                    className="ws-job-pre"
                    onScroll={(e) => {
                      const el = e.currentTarget;
                      const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
                      setJobStreams((prev) => {
                        const cur = prev[job.jobId];
                        if (!cur || cur.followBottom === atBottom) return prev;
                        return {
                          ...prev,
                          [job.jobId]: { ...cur, followBottom: atBottom },
                        };
                      });
                    }}
                  >
                    {stream?.text
                      ? stream.text
                      : stream?.loading
                        ? "正在拉取实时输出…"
                        : isRunning
                          ? "（进程正在后台运行，暂未产生标准输出…）"
                          : "（该进程未产生文本输出）"}
                  </pre>
                </div>
              </Collapse>
            </div>
          );
        })}
      </div>
    );
  };

  const renderFolderBlock = (opts: {
    folderId: string;
    name: string;
    pathHint: string;
    project: TargetItem | null;
  }) => {
    const { folderId, name, pathHint, project } = opts;
    const childSessions = sessionsByFolder.get(folderId) ?? [];
    const collapsed = !!collapsedFolders[folderId];
    const menuKey = `folder-${folderId}`;
    const isMenuOpen = ctxMenu?.menuKey === menuKey;
    const isFolderSelected =
      mainView === "workspace" && selection?.kind === "workspace" && selection.id === folderId;
    const isComposeTargetingFolder =
      mainView === "workspace" && selection?.kind === "compose" && selection.targetId === folderId;
    const hasChildSelected =
      mainView === "workspace" &&
      selection?.kind === "session" &&
      childSessions.some((c) => c.id === selection.id);

    const isOpen =
      !collapsed && (childSessions.length > 0 || isFolderSelected || isComposeTargetingFolder);
    const showAll = !!expandedAllFolders[folderId];
    const displayedChildren = showAll
      ? childSessions
      : childSessions.slice(0, MAX_VISIBLE_CHILDREN);
    const hiddenCount = childSessions.length - displayedChildren.length;

    const menuPayload: NonNullable<ContextMenuState> = project
      ? { x: 0, y: 0, menuKey, kind: "project", project }
      : { x: 0, y: 0, menuKey, kind: "default_workspace" };

    const handleFolderActivate = () => {
      if (isFolderSelected || hasChildSelected) {
        setCollapsedFolders((prev) => ({ ...prev, [folderId]: !prev[folderId] }));
        if (!isFolderSelected) {
          setMainView("workspace");
          setSelection({ kind: "workspace", id: folderId });
        }
      } else {
        setMainView("workspace");
        setSelection({ kind: "workspace", id: folderId });
        if (collapsed) {
          setCollapsedFolders((prev) => ({ ...prev, [folderId]: false }));
        }
      }
    };

    return (
      <div key={folderId} className="ws-folder-block">
        <div
          role="button"
          tabIndex={0}
          className={[
            "ws-row",
            "ws-row--folder",
            isFolderSelected ? "is-selected" : "",
            isMenuOpen ? "is-menu-open" : "",
          ]
            .filter(Boolean)
            .join(" ")}
          onClick={handleFolderActivate}
          onKeyDown={(e) => {
            if (e.target !== e.currentTarget) return;
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              handleFolderActivate();
            }
          }}
          onContextMenu={(e) => openContextMenu(e, menuPayload)}
        >
          {isOpen ? (
            <IconFolderOpen size={17} className="ws-row__icon" />
          ) : (
            <IconFolder size={17} className="ws-row__icon" />
          )}
          <span className="ws-row__text" title={pathHint ? `${name} · ${pathHint}` : name}>
            {name}
          </span>
          {project && project.nodeId && project.nodeId !== "local" && (
            <span
              className={`ws-node-pill ${nodeMap.get(project.nodeId)?.online ? "is-online" : ""}`}
              title={`远端设备节点：${nodeMap.get(project.nodeId)?.label || project.nodeId}`}
            >
              {nodeMap.get(project.nodeId)?.label || project.nodeId}
            </span>
          )}
          <div className="ws-row__actions">
            <button
              type="button"
              className="ws-row__act"
              title="更多操作"
              onClick={(e) => openAnchorMenu(e, menuPayload)}
            >
              <IconMoreHorizontal size={15} />
            </button>
            <button
              type="button"
              className="ws-row__act"
              title={`在「${name}」新建会话`}
              onClick={(e) => {
                e.stopPropagation();
                openNewChatView(project);
              }}
            >
              <IconCompose size={15} />
            </button>
          </div>
        </div>

        <div className={`ws-folder-collapse ${isOpen ? "is-open" : ""}`}>
          <div className="ws-folder-children">
            {childSessions.length === 0 ? (
              <button
                type="button"
                className="ws-empty-hint"
                onClick={() => openNewChatView(project)}
              >
                暂无会话 · 点击新建
              </button>
            ) : (
              <>
                {displayedChildren.map((s) => renderSessionRow(s, "child"))}
                {hiddenCount > 0 && (
                  <button
                    type="button"
                    className="ws-row ws-row--child ws-row--more"
                    onClick={() => setExpandedAllFolders((prev) => ({ ...prev, [folderId]: true }))}
                  >
                    <span className="ws-row__more-text">展开显示</span>
                  </button>
                )}
                {showAll && childSessions.length > MAX_VISIBLE_CHILDREN && (
                  <button
                    type="button"
                    className="ws-row ws-row--child ws-row--more"
                    onClick={() => setExpandedAllFolders((prev) => ({ ...prev, [folderId]: false }))}
                  >
                    <span className="ws-row__more-text">收起</span>
                  </button>
                )}
              </>
            )}
          </div>
        </div>
      </div>
    );
  };

  const isComposeSelected = mainView === "workspace" && selection?.kind === "compose";
  const composeBasePrompt =
    selection?.kind === "compose"
      ? selectedWorkspaceProject
        ? buildNewProjectChatPrompt(selectedWorkspaceProject)
        : buildNewDefaultChatPrompt()
      : "";
  const composePrompt =
    composeBasePrompt && composeTask.trim()
      ? `${composeBasePrompt}${composeTask.trim()}`
      : composeBasePrompt;
  const composeWorkspaceTitle = selectedWorkspaceProject
    ? projectDisplayName(selectedWorkspaceProject)
    : "默认工作区";
  const composeTargetDir = selectedWorkspaceProject
    ? formatPath(selectedWorkspaceProject.path)
    : formatPath(defaultRoot);

  const handleCopyComposePrompt = () => {
    void copyText(composePrompt, "已复制新会话绑定指令");
    setComposeCopied(true);
    if (composeCopyTimerRef.current) window.clearTimeout(composeCopyTimerRef.current);
    composeCopyTimerRef.current = window.setTimeout(() => setComposeCopied(false), 1600);
  };

  const activeWorkspaceFolderId = selection?.kind === "workspace" ? selection.id : null;
  const activeWorkspaceChildren = activeWorkspaceFolderId
    ? sessionsByFolder.get(activeWorkspaceFolderId) ?? []
    : [];

  const sessionProviderMeta = selectedSession
    ? providerDisplayLabel(selectedSession.webProvider, selectedSession.clientName)
    : { label: "网页会话", cls: "" };

  const isFixedViewportStage =
    mainView === "workspace" && Boolean(selectedSession) && selection?.kind !== "compose";

  const settingsTabSwitcher = (
    <Segmented
      value={settingsTab}
      options={SETTINGS_TABS}
      onChange={(v) => setSettingsTab(v as SettingsSubTab)}
    />
  );

  return (
    <div className="app-canvas">
      {/* 左侧 study 3.0 一体式磨砂玻璃侧边栏（64px 品牌头 + 分组导航 + 会话树 + 底部内敛状态与外观） */}
      <aside
        className="vgo-rail uni-rail"
        aria-label="项目会话与主导航"
        onContextMenu={(e) => openContextMenu(e, { x: 0, y: 0, kind: "blank" })}
      >
        <div className="uni-rail__card">
          <div className="uni-rail__head">
            <button
              type="button"
              className="uni-brand"
              onClick={() => {
                setMainView("workspace");
                if (logicalSessions.length > 0) {
                  setSelection({ kind: "session", id: logicalSessions[0].id });
                } else {
                  setSelection({ kind: "workspace", id: DEFAULT_WORKSPACE_ID });
                }
              }}
            >
              <span className="uni-brand__mark">
                <IconNexusLogo size={20} theme={resolvedTheme} />
              </span>
              <strong className="uni-brand__title">Nexus MCP</strong>
            </button>

            <div className="ws-pane__tools">
              <button
                type="button"
                className={`ws-tool-btn ${focusActive ? "is-active" : ""}`}
                title={focusActive ? "当前仅看活跃 AI（点击显示全部）" : "聚焦当前活跃 AI"}
                aria-pressed={focusActive}
                onClick={() => setFocusActive((v) => !v)}
              >
                <IconFilter size={15} />
                {focusActive && <span className="ws-tool-btn__dot" />}
              </button>
              <button
                type="button"
                className={`ws-tool-btn ${showSearch ? "is-active" : ""}`}
                title="搜索项目或会话"
                onClick={() => {
                  setShowSearch((v) => {
                    if (v) setSearch("");
                    return !v;
                  });
                }}
              >
                <IconSearch size={15} />
              </button>
            </div>
          </div>

          <nav className="uni-rail__quick" aria-label="快捷入口">
            <button
              type="button"
              className={`ws-row ws-row--nav ${isComposeSelected ? "is-selected" : ""}`}
              onClick={() => openNewChatView(null)}
            >
              <IconNavNewChat size={17} className="ws-row__icon" />
              <span className="ws-row__text">新聊天</span>
            </button>

            <button
              type="button"
              className={`ws-row ws-row--nav ${mainView === "jobs" ? "is-selected" : ""}`}
              onClick={() => {
                if (globalRunningJobs.length > 0) {
                  const top = globalRunningJobs[0];
                  setExpandedJobs((prev) => ({ ...prev, [top.jobId]: true }));
                  const existing = jobStreamsRef.current[top.jobId];
                  void pullJobOutput(top.jobId, existing ? existing.nextOffset : 0);
                }
                setMainView("jobs");
              }}
            >
              <IconActivity size={17} className="ws-row__icon" />
              <span className="ws-row__text">后台进程</span>
              {globalRunningJobs.length > 0 ? (
                <span className="ws-rail-job-pill is-running">
                  <span className="ws-rail-job-pill__dot" />
                  <span>
                    {globalRunningJobs.length} · {formatLiveElapsed(longestGlobalRunningMs, true)}
                  </span>
                </span>
              ) : bgJobs.length > 0 ? (
                <span className="ws-rail-job-pill">{bgJobs.length}</span>
              ) : null}
            </button>

            <button
              type="button"
              className={`ws-row ws-row--nav ${mainView === "dashboard" ? "is-selected" : ""}`}
              onClick={() => setMainView("dashboard")}
            >
              <IconNavDashboard size={17} className="ws-row__icon" />
              <span className="ws-row__text">仪表盘</span>
            </button>

            <button
              type="button"
              className={`ws-row ws-row--nav ${mainView === "settings" ? "is-selected" : ""}`}
              onClick={() => {
                if (pendingKnocksCount > 0) setSettingsTab("nodes");
                setMainView("settings");
              }}
            >
              <IconNavGear size={17} className="ws-row__icon" />
              <span className="ws-row__text">系统设置</span>
              {pendingKnocksCount > 0 && (
                <span className="ws-knock-dot" title={`${pendingKnocksCount} 台局域网设备请求接入`} />
              )}
            </button>

            <Collapse open={showSearch}>
              <div className="uni-rail__search">
                <TextInput
                  autoFocus
                  size="sm"
                  value={search}
                  onChange={(val) => setSearch(val)}
                  placeholder="搜索项目或会话…"
                  prefix={<IconSearch size={14} />}
                />
              </div>
            </Collapse>
          </nav>

          <div className="ws-pane__body">
            {loading ? (
              <div className="ws-pane__empty nx-muted">加载中…</div>
            ) : (
              <div className="ws-tree">
                {pinnedList.length > 0 && (
                  <div className="ws-section">
                    <div className="ws-section__head">
                      <span className="ws-section__label">置顶会话</span>
                    </div>
                    {pinnedList.map((s) => renderSessionRow(s, "standalone"))}
                  </div>
                )}

                <div className="ws-section">
                  <div className="ws-section__head">
                    <span className="ws-section__label">
                      {focusActive ? `活跃项目会话 (${activeLogicalCount})` : "工作区与会话"}
                    </span>
                    <button
                      type="button"
                      className="ws-section__add"
                      title="新建工作项目"
                      onClick={openCreateProject}
                    >
                      <IconPlus size={14} />
                    </button>
                  </div>

                  {showDefaultFolder &&
                    renderFolderBlock({
                      folderId: DEFAULT_WORKSPACE_ID,
                      name: "默认工作区",
                      pathHint: formatPath(defaultRoot),
                      project: null,
                    })}

                  {visibleProjects.map((proj) =>
                    renderFolderBlock({
                      folderId: proj.id,
                      name: projectDisplayName(proj),
                      pathHint: formatPath(proj.path),
                      project: proj,
                    })
                  )}

                  {!showDefaultFolder && visibleProjects.length === 0 && (
                    <div className="ws-pane__empty nx-muted">
                      {focusActive ? "当前没有活跃中的 AI 会话" : "未找到匹配的工作区"}
                    </div>
                  )}
                </div>
              </div>
            )}
          </div>

          {/* 侧栏底部一体式状态与外观行（与上方导航左缘对齐，靠留白自然收尾） */}
          <div className="uni-rail__foot">
            <button
              type="button"
              className="uni-rail__status-btn"
              title="点击查看服务仪表盘"
              onClick={() => setMainView("dashboard")}
            >
              <span className={`uni-status-dot ${healthy ? "is-ok" : "is-err"}`} />
              <span className="uni-rail__status-text">
                <strong>{svcRunning ? "服务在线" : "服务已停"}</strong>
                <small>
                  :{status?.service.port ?? 8787} · v{status?.version ?? "0.7.0"}
                </small>
              </span>
            </button>

            <div className="uni-rail__foot-acts">
              {dormantRawCount > 0 && (
                <button
                  type="button"
                  className="ws-tool-btn"
                  disabled={pruning}
                  title={`清理 ${dormantRawCount} 条休眠连接`}
                  onClick={handlePruneDormant}
                >
                  <IconArchive size={14} />
                </button>
              )}
              <button
                type="button"
                className={`uni-dock__theme-btn ${themePop ? "is-pop" : ""}`.trim()}
                title={`${themeLabel}（点击切换）`}
                onClick={(e) => {
                  setThemePop(true);
                  if (themePopTimerRef.current) window.clearTimeout(themePopTimerRef.current);
                  themePopTimerRef.current = window.setTimeout(() => setThemePop(false), 240);
                  onCycleTheme(e);
                }}
              >
                {themeMode === "light" ? (
                  <IconSun size={14} />
                ) : themeMode === "dark" ? (
                  <IconMoon size={14} />
                ) : (
                  <IconMonitor size={14} />
                )}
                <span>{themeShortLabel}</span>
              </button>
            </div>
          </div>
        </div>
      </aside>

      {/* 右侧 study 3.0 纯净内容画布（第一行 .st-page-head 与左侧 64px 品牌区水平对齐，切页永不跳动） */}
      <main className={`vgo-inset-stage ${isFixedViewportStage ? "is-fixed" : ""}`.trim()}>
        {mainView === "jobs" ? (
          <div className="st-page-container">
            <PageHead
              fused
              meta={
                <>
                  <StatusIndicator
                    tone={globalRunningJobs.length > 0 ? "success" : "neutral"}
                    label={
                      globalRunningJobs.length > 0
                        ? `${globalRunningJobs.length} 个后台进程运行中`
                        : "当前无运行中进程"
                    }
                  />
                  {bgJobs.length > 0 && (
                    <span className="nx-muted">
                      共 <strong>{bgJobs.length}</strong> 条任务记录
                    </span>
                  )}
                </>
              }
              actions={
                <>
                  {bgJobs.length > 0 && (
                    <>
                      <Segmented
                        size="sm"
                        value={jobsStatusFilter}
                        onChange={setJobsStatusFilter}
                        options={[
                          { value: "all", label: `全部 (${bgJobs.length})` },
                          { value: "running", label: `运行中 (${globalRunningJobs.length})` },
                        ]}
                      />
                      <TextInput
                        value={jobsSearchQuery}
                        onChange={setJobsSearchQuery}
                        placeholder="搜索命令、节点或 PID…"
                        prefix={<IconSearch size={15} />}
                      />
                    </>
                  )}
                  <Button
                    disabled={jobsRefreshing}
                    onClick={() => {
                      setJobsRefreshing(true);
                      void loadAll(false).finally(() => setJobsRefreshing(false));
                    }}
                  >
                    <IconRefresh size={15} className={jobsRefreshing ? "is-spinning" : ""} />
                    刷新
                  </Button>
                </>
              }
            />

            <div key="jobs-stage" className="st-stage-body st-stage-in">
              <TableCard fusedTop>
              {bgJobs.length === 0 ? (
                <EmptyState
                  icon={<IconActivity size={20} />}
                  title="当前没有后台进程"
                  desc="长耗时构建、测试或前台超过默认超时自动转入后台的任务会在此实时计时，点击进程行即可展开输出流。"
                />
              ) : visibleGlobalStageJobs.length === 0 ? (
                <div className="st-table-foot-hint">
                  <span>没有匹配当前筛选条件的后台进程</span>
                  <button
                    type="button"
                    className="st-cell-link"
                    onClick={() => {
                      setJobsStatusFilter("all");
                      setJobsSearchQuery("");
                    }}
                  >
                    清除筛选条件
                  </button>
                </div>
              ) : (
                <div className="jobs-table-list">
                  {visibleGlobalStageJobs.map((job) => {
                    const isOpen = !!expandedJobs[job.jobId];
                    const stream = jobStreams[job.jobId];
                    const effStatus = stream?.status === "exited" ? "exited" : job.status;
                    const isRunning = effStatus === "running";
                    const effExitCode =
                      stream?.exitCode !== undefined ? stream.exitCode : job.exitCode;
                    const effReason =
                      stream?.terminatedReason !== undefined
                        ? stream.terminatedReason
                        : job.terminatedReason;
                    const isKilled = effReason === "killed";
                    const isErr =
                      !isRunning &&
                      (isKilled ||
                        (effExitCode !== null &&
                          effExitCode !== undefined &&
                          effExitCode !== 0) ||
                        Boolean(effReason && effExitCode === null));
                    const liveMs = computeJobLiveElapsedMs(job);
                    const timerLabel = formatLiveElapsed(liveMs, isRunning);
                    const subMatch = job.sessionId
                      ? subagentLookup.get(job.sessionId) ??
                        subagentLookup.get(shortSid(job.sessionId))
                      : undefined;
                    const subDisplay = subMatch ? resolveSubagentDisplay(subMatch.sa) : null;
                    const nodeLabel =
                      job.nodeId === "local" ? "local" : job.nodeLabel || job.nodeId;
                    const totalBytes = stream
                      ? Math.max(stream.totalBytes, job.totalBytes)
                      : job.totalBytes;
                    const killing = Boolean(killingJobs[job.jobId]);
                    const subFacts = [
                      job.pid ? `PID ${job.pid}` : null,
                      job.targetLabel || (job.cwd ? formatPath(job.cwd) : null),
                      job.startedAtMs ? `${formatHHMMSS(job.startedAtMs)} 启动` : null,
                      totalBytes > 0 ? `输出 ${formatByteSize(totalBytes)}` : null,
                    ].filter(Boolean);

                    return (
                      <div
                        key={job.jobId}
                        className={[
                          "jobs-row-item",
                          isRunning ? "is-running" : "",
                          isOpen ? "is-open" : "",
                        ]
                          .filter(Boolean)
                          .join(" ")}
                      >
                        <div
                          role="button"
                          tabIndex={0}
                          aria-expanded={isOpen}
                          className="jobs-row-item__head"
                          onClick={() => toggleJobExpand(job)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              toggleJobExpand(job);
                            }
                          }}
                        >
                          <div className="jobs-card__main">
                            <span
                              className={`oauth-state-dot ${
                                isRunning
                                  ? "is-in_use"
                                  : isKilled
                                    ? "is-never_used"
                                    : isErr
                                      ? "is-failed"
                                      : "is-done"
                              }`}
                            />
                            <div className="jobs-card__info">
                              <div className="jobs-card__title-line">
                                <CodeTag>{job.jobId}</CodeTag>
                                <span className="jobs-card__cmd" title={job.commandSummary}>
                                  {job.commandSummary || "(后台任务)"}
                                </span>
                                <CodeTag>{nodeLabel}</CodeTag>
                                {job.origin === "promoted_bash" && <Badge>超时转后台</Badge>}
                                {subMatch && subDisplay && (
                                  <Badge tone="brand">
                                    子代理 #{subMatch.sa.index} · {subDisplay.roleLabel}
                                  </Badge>
                                )}
                              </div>
                              <div className="jobs-card__sub-line">{subFacts.join(" · ")}</div>
                            </div>
                          </div>

                          <div className="jobs-card__aside">
                            {!isRunning && (
                              <Badge
                                tone={isKilled ? "warning" : isErr ? "danger" : "neutral"}
                              >
                                {isKilled
                                  ? "已终止"
                                  : isErr &&
                                      effExitCode !== null &&
                                      effExitCode !== undefined
                                    ? `退出码 ${effExitCode}`
                                    : isErr
                                      ? effReason || "异常退出"
                                      : "已完成"}
                              </Badge>
                            )}

                            <span
                              className={`jobs-card__timer ${isRunning ? "is-running" : ""}`}
                            >
                              {timerLabel}
                            </span>

                            {isRunning && (
                              <Button
                                size="xs"
                                variant="danger"
                                disabled={killing}
                                title="终止该后台进程及其派生子进程树"
                                onClick={(e) => {
                                  void handleKillJob(job, e);
                                }}
                              >
                                <IconStop size={12} />
                                {killing ? "终止中…" : "终止"}
                              </Button>
                            )}

                            <span className={`jobs-card__chev ${isOpen ? "is-open" : ""}`}>
                              <IconChevronDown size={15} />
                            </span>
                          </div>
                        </div>

                        <Collapse open={isOpen}>
                          <div className="jobs-row-item__drawer">
                            <div className="jobs-card__drawer-bar">
                              <div className="nx-row">
                                <span className="nx-muted nx-mono">
                                  {job.cwd ? formatPath(job.cwd) : job.jobId}
                                </span>
                                {stream?.spillCapped && (
                                  <Badge tone="warning">已达 10 MB 落盘上限</Badge>
                                )}
                              </div>

                              <div className="nx-row">
                                {stream && !stream.followBottom && (
                                  <Button
                                    size="xs"
                                    variant="tonal"
                                    onClick={() => {
                                      setJobStreams((prev) =>
                                        prev[job.jobId]
                                          ? {
                                              ...prev,
                                              [job.jobId]: {
                                                ...prev[job.jobId],
                                                followBottom: true,
                                              },
                                            }
                                          : prev
                                      );
                                      const pre = jobPreRefs.current[job.jobId];
                                      if (pre) pre.scrollTop = pre.scrollHeight;
                                    }}
                                  >
                                    <IconChevronDown size={13} />
                                    贴底跟随
                                  </Button>
                                )}
                                <Button
                                  size="xs"
                                  variant="ghost"
                                  disabled={Boolean(stream?.loading)}
                                  onClick={() => {
                                    void pullJobOutput(job.jobId, stream?.nextOffset ?? 0);
                                  }}
                                >
                                  <IconRefresh
                                    size={13}
                                    className={stream?.loading ? "is-spinning" : ""}
                                  />
                                  刷新
                                </Button>
                                {stream?.text && (
                                  <CopyButton size="xs" text={stream.text} label="复制输出" />
                                )}
                              </div>
                            </div>

                            <pre
                              ref={(el) => {
                                jobPreRefs.current[job.jobId] = el;
                              }}
                              className="st-code-block"
                              style={{ maxHeight: 340 }}
                              onScroll={(e) => {
                                const el = e.currentTarget;
                                const atBottom =
                                  el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
                                setJobStreams((prev) => {
                                  const cur = prev[job.jobId];
                                  if (!cur || cur.followBottom === atBottom) return prev;
                                  return {
                                    ...prev,
                                    [job.jobId]: { ...cur, followBottom: atBottom },
                                  };
                                });
                              }}
                            >
                              {stream?.text
                                ? stream.text
                                : stream?.loading
                                  ? "正在拉取实时输出…"
                                  : isRunning
                                    ? "进程正在后台运行，暂未产生标准输出…"
                                    : "该进程未产生文本输出"}
                            </pre>
                          </div>
                        </Collapse>
                      </div>
                    );
                  })}
                </div>
              )}
              </TableCard>
            </div>
          </div>
        ) : mainView === "dashboard" ? (
          <DashboardPage
            status={status}
            targetCount={targets.length}
            defaultRoot={defaultRoot}
            activeSessions={activeLogicalCount}
            dormantSessions={Math.max(0, logicalSessions.length - activeLogicalCount)}
            nodeCount={remoteNodes.length}
            onlineNodeCount={remoteNodes.filter((n) => n.online).length}
            svcBusy={svcBusy}
            onServiceAction={onServiceAction}
            onNavigate={(dest) => {
              if (dest === "workspace") {
                setMainView("workspace");
              } else if (dest === "jobs") {
                setMainView("jobs");
              } else {
                setSettingsTab(dest);
                setMainView("settings");
              }
            }}
          />
        ) : mainView === "settings" ? (
          <div className="st-page-container">
            <PageHead
              fused={settingsTab === "nodes" && nodesHeadFused}
              meta={
                <>
                  {settingsTabSwitcher}
                  <div ref={setSettingsMetaSlot} className="st-head-slot-meta vgo-fade-in" />
                </>
              }
              actions={
                <div ref={setSettingsActionsSlot} className="st-page-head__actions vgo-fade-in" />
              }
            />
            {(visitedSettingsTabs.nodes || settingsTab === "nodes") && (
              <NodesPage
                active={settingsTab === "nodes"}
                status={status}
                onRefresh={onRefreshStatus}
                headMetaSlot={settingsMetaSlot}
                headActionsSlot={settingsActionsSlot}
                onFusedChange={setNodesHeadFused}
              />
            )}
            {(visitedSettingsTabs.access || settingsTab === "access") && (
              <AccessPage
                active={settingsTab === "access"}
                status={status}
                onRefresh={onRefreshStatus}
                headMetaSlot={settingsMetaSlot}
                headActionsSlot={settingsActionsSlot}
              />
            )}
            {(visitedSettingsTabs.advanced || settingsTab === "advanced") && (
              <AdvancedPage
                active={settingsTab === "advanced"}
                onRefresh={onRefreshStatus}
                headMetaSlot={settingsMetaSlot}
                headActionsSlot={settingsActionsSlot}
              />
            )}
          </div>
        ) : selection?.kind === "compose" ? (
            <div className="ws-codex-stage st-stage-in">
              <div className="ws-codex-hero">
                <div className="ws-codex-emblem">
                  <IconNexusLogo size={26} theme={resolvedTheme} />
                </div>
                <h2 className="ws-codex-headline">
                  在{" "}
                  <button
                    ref={heroProjBtnRef}
                    type="button"
                    aria-haspopup="listbox"
                    aria-expanded={projPickerOpen}
                    className={`ws-hero-proj-btn ${projPickerOpen ? "is-open" : ""}`}
                    title="点击切换工作项目或新建项目"
                    onClick={() => setProjPickerOpen((v) => !v)}
                  >
                    <span>{composeWorkspaceTitle}</span>
                    <IconChevronDown size={15} className="ws-proj-chev" />
                  </button>{" "}
                  开始新会话
                </h2>
                <p className="ws-codex-sub">
                  选定工作区并复制下方绑定指令，粘贴到网页 AI 对话框即可建立实时连接
                </p>
              </div>

              <div className="ws-codex-composer-shell">
                {projPopoverPresence.mounted && (
                  <div
                    ref={projPopoverRef}
                    data-state={projPopoverPresence.state}
                    className="ws-proj-popover"
                    role="dialog"
                    aria-label="选择工作项目"
                  >
                    <div className="ws-proj-popover__search">
                      <IconSearch size={14} />
                      <input
                        ref={projSearchInputRef}
                        type="text"
                        className="ws-proj-popover__input"
                        value={projPickerQuery}
                        onChange={(e) => {
                          setProjPickerQuery(e.target.value);
                          setProjHighlightIdx(0);
                        }}
                        onKeyDown={(e) => {
                          if (e.nativeEvent.isComposing) return;
                          if (e.key === "ArrowDown") {
                            e.preventDefault();
                            if (pickerProjects.length > 0) {
                              setProjHighlightIdx((prev) => (prev + 1) % pickerProjects.length);
                            }
                          } else if (e.key === "ArrowUp") {
                            e.preventDefault();
                            if (pickerProjects.length > 0) {
                              setProjHighlightIdx(
                                (prev) => (prev - 1 + pickerProjects.length) % pickerProjects.length
                              );
                            }
                          } else if (e.key === "Enter") {
                            e.preventDefault();
                            const picked = pickerProjects[projHighlightIdx] ?? pickerProjects[0];
                            if (picked) {
                              setSelection({ kind: "compose", targetId: picked.id });
                              setComposeCopied(false);
                              setProjPickerOpen(false);
                              setProjPickerQuery("");
                            }
                          }
                        }}
                        placeholder="搜索项目名称或路径…"
                      />
                    </div>

                    <div className="ws-proj-popover__list" role="listbox">
                      {pickerProjects.length === 0 ? (
                        <div className="ws-proj-popover__empty">
                          {targets.length === 0 ? "尚未创建项目，可点击下方新建" : "未找到匹配的项目"}
                        </div>
                      ) : (
                        pickerProjects.map((proj, idx) => {
                          const selected = selectedWorkspaceProject?.id === proj.id;
                          const highlighted = idx === projHighlightIdx;
                          return (
                            <button
                              key={proj.id}
                              type="button"
                              role="option"
                              aria-selected={selected}
                              className={`ws-proj-popover__item ${selected ? "is-selected" : ""} ${highlighted ? "is-highlighted" : ""}`.trim()}
                              onMouseEnter={() => setProjHighlightIdx(idx)}
                              onClick={() => {
                                setSelection({ kind: "compose", targetId: proj.id });
                                setComposeCopied(false);
                                setProjPickerOpen(false);
                                setProjPickerQuery("");
                              }}
                            >
                              <IconFolder size={15} />
                              <span className="ws-proj-popover__name">{projectDisplayName(proj)}</span>
                              {selected && (
                                <span className="ws-proj-popover__check">
                                  <IconCheck size={14} />
                                </span>
                              )}
                            </button>
                          );
                        })
                      )}
                    </div>

                    <div className="ws-proj-popover__foot">
                      <button
                        type="button"
                        className="ws-proj-popover__item"
                        onClick={() => {
                          setProjPickerOpen(false);
                          setProjPickerQuery("");
                          openCreateProject();
                        }}
                      >
                        <IconPlus size={15} />
                        <span className="ws-proj-popover__name">新建项目</span>
                      </button>

                      <button
                        type="button"
                        className={`ws-proj-popover__item ws-proj-popover__item--muted ${
                          !selectedWorkspaceProject ? "is-selected" : ""
                        }`}
                        onClick={() => {
                          setSelection({ kind: "compose", targetId: null });
                          setComposeCopied(false);
                          setProjPickerOpen(false);
                          setProjPickerQuery("");
                        }}
                      >
                        <IconFolderOpen size={15} />
                        <span className="ws-proj-popover__name">使用默认全局工作区</span>
                        {!selectedWorkspaceProject && (
                          <span className="ws-proj-popover__check">
                            <IconCheck size={14} />
                          </span>
                        )}
                      </button>
                    </div>
                  </div>
                )}

                {/* study 3.0 单层干净实底卡片（去除双层灰框套娃） */}
                <div className="ws-codex-card">
                  <div className="ws-codex-card__bar">
                    <div className="ws-codex-ctx-left">
                      <button
                        ref={projPillBtnRef}
                        type="button"
                        aria-haspopup="listbox"
                        aria-expanded={projPickerOpen}
                        className={`ws-codex-proj-pill ${projPickerOpen ? "is-open" : ""}`}
                        onClick={() => setProjPickerOpen((v) => !v)}
                      >
                        <IconFolder size={14} />
                        <span>
                          {selectedWorkspaceProject
                            ? projectDisplayName(selectedWorkspaceProject)
                            : "默认工作区"}
                        </span>
                        <IconChevronDown size={12} className="ws-proj-chev" />
                      </button>

                      <Badge>
                        {selectedWorkspaceProject &&
                        selectedWorkspaceProject.nodeId &&
                        selectedWorkspaceProject.nodeId !== "local"
                          ? nodeMap.get(selectedWorkspaceProject.nodeId)?.label ||
                            selectedWorkspaceProject.nodeId
                          : "本机节点"}
                      </Badge>
                    </div>

                    <CodeTag
                      title={
                        composeTargetDir
                          ? `当前目录：${composeTargetDir}（点击复制）`
                          : "默认工作区目录"
                      }
                      onClick={() => void copyText(composeTargetDir, "已复制工作路径")}
                    >
                      {composeTargetDir || "默认工作区"}
                    </CodeTag>
                  </div>

                  <div className="ws-codex-card__body">
                    <textarea
                      className="ws-codex-textarea"
                      rows={2}
                      value={composeTask}
                      onChange={(e) => {
                        setComposeTask(e.target.value);
                        if (composeCopied) setComposeCopied(false);
                      }}
                      onKeyDown={(e) => {
                        if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                          e.preventDefault();
                          handleCopyComposePrompt();
                        }
                      }}
                      placeholder="输入首条任务需求（可选，复制时自动拼入下方绑定指令）…"
                    />

                    <pre className="st-code-block">{composePrompt}</pre>
                  </div>

                  <div className="ws-codex-card__foot">
                    <div className="nx-row" style={{ gap: 10 }}>
                      <Button size="sm" variant="ghost" onClick={openCreateProject}>
                        <IconPlus size={14} />
                        新建项目
                      </Button>
                      <span className="nx-muted">Ctrl + Enter 快捷复制</span>
                    </div>

                    <Button size="sm" variant="primary" onClick={handleCopyComposePrompt}>
                      {composeCopied ? <IconCheck size={15} /> : <IconCopy size={15} />}
                      {composeCopied ? "已复制指令" : "复制绑定指令"}
                    </Button>
                  </div>
                </div>
              </div>
            </div>
          ) : selectedSession ? (
            <div className="ws-workbench">
              {/* 顶栏：与左侧 64px 品牌区水平对齐的 study 3.0 .st-page-head（静止不跳动） */}
              <PageHead
                meta={
                  <>
                    <h2 className="st-page-head__title">{resolveSessionTitle(selectedSession)}</h2>
                    <StatusIndicator
                      tone={selectedSession.active ? "success" : "neutral"}
                      label={selectedSession.active ? "活跃" : "休眠"}
                    />
                    {selectedSession.subagents.length > 0 && (
                      <Badge
                        tone={
                          selectedSession.subagents.some((sa) => sa.active)
                            ? "brand"
                            : "neutral"
                        }
                      >
                        {selectedSession.subagents.some((sa) => sa.active)
                          ? `${selectedSession.subagents.filter((sa) => sa.active).length}/${selectedSession.subagents.length} 子代理`
                          : `${selectedSession.subagents.length} 子代理`}
                      </Badge>
                    )}
                    <CodeTag
                      title="点击复制当前工作路径"
                      onClick={() =>
                        void copyText(
                          resolveSessionWorkspacePath(selectedSession),
                          "已复制工作路径"
                        )
                      }
                    >
                      <IconFolder size={13} />
                      <span>
                        {selectedWorkspaceProject
                          ? `${projectDisplayName(selectedWorkspaceProject)} · `
                          : ""}
                        {resolveSessionWorkspacePath(selectedSession) || "-"}
                      </span>
                    </CodeTag>
                    <div className="nx-row" style={{ gap: 2 }}>
                      <button
                        type="button"
                        className="ws-tool-btn"
                        title="重命名会话"
                        onClick={() => openRenameSession(selectedSession)}
                      >
                        <IconEdit size={14} />
                      </button>
                      <button
                        type="button"
                        className="ws-tool-btn"
                        title="更多会话操作"
                        onClick={(e) =>
                          openAnchorMenu(e, {
                            x: 0,
                            y: 0,
                            menuKey: `topbar-sess-${selectedSession.id}`,
                            kind: "session",
                            session: selectedSession,
                          })
                        }
                      >
                        <IconMoreHorizontal size={14} />
                      </button>
                    </div>
                  </>
                }
                actions={
                  <>
                    {globalRunningJobs.length > 0 && (
                      <button
                        type="button"
                        className="ws-live-jobs-pill"
                        title="存在正在后台运行的进程，点击查看实时输出流"
                        onClick={() => jumpToRunningJobs(false)}
                      >
                        <span className="ws-live-jobs-pill__dot" />
                        <IconActivity size={13} />
                        <span>
                          {sessionRunningJobs.length > 0
                            ? `${sessionRunningJobs.length} 个后台进程`
                            : `全局 ${globalRunningJobs.length} 个进程`}
                        </span>
                        <span className="ws-live-jobs-pill__timer">
                          {formatLiveElapsed(
                            sessionRunningJobs.length > 0
                              ? Math.max(...sessionRunningJobs.map(computeJobLiveElapsedMs))
                              : longestGlobalRunningMs,
                            true
                          )}
                        </span>
                      </button>
                    )}

                    <div className="ws-web-capsule">
                      <button
                        type="button"
                        className="ws-web-capsule__main"
                        title={
                          selectedSession.webUrl
                            ? `网页会话：${selectedSession.webUrl}（点击修改关联）`
                            : "点击关联浏览器中的网页会话链接或 ID"
                        }
                        onClick={() => {
                          void openWebLinkModal(selectedSession);
                        }}
                      >
                        <span
                          className={`ws-web-capsule__dot ${selectedSession.webUrl ? "is-bound" : ""}`}
                        />
                        <span className={`ws-web-capsule__provider ${sessionProviderMeta.cls}`}>
                          {sessionProviderMeta.label}
                        </span>
                        <span className="ws-web-capsule__id">
                          {selectedSession.webChatId
                            ? selectedSession.webChatId
                            : `#${shortSid(selectedSession.id)}`}
                        </span>
                      </button>

                      <span className="ws-web-capsule__sep" />

                      <button
                        type="button"
                        className={`ws-web-capsule__btn ${copiedKey === "web-url" ? "is-copied" : ""}`.trim()}
                        title={
                          selectedSession.webUrl
                            ? "复制网页会话链接"
                            : "尚未关联链接，点击粘贴网页会话地址"
                        }
                        onClick={() => {
                          if (selectedSession.webUrl) {
                            void copyText(selectedSession.webUrl, "已复制网页会话链接", "web-url");
                          } else {
                            void openWebLinkModal(selectedSession);
                          }
                        }}
                      >
                        {copiedKey === "web-url" ? <IconCheck size={14} /> : <IconLink size={14} />}
                      </button>

                      <button
                        type="button"
                        className="ws-web-capsule__btn"
                        title={
                          selectedSession.webUrl
                            ? "在浏览器中打开该网页会话"
                            : "尚未关联链接，点击设置网页直达地址"
                        }
                        onClick={() => {
                          if (
                            selectedSession.webUrl &&
                            /^https?:\/\//i.test(selectedSession.webUrl)
                          ) {
                            window.open(selectedSession.webUrl, "_blank", "noopener,noreferrer");
                          } else {
                            void openWebLinkModal(selectedSession);
                          }
                        }}
                      >
                        <IconExternalLink size={14} />
                      </button>
                    </div>
                  </>
                }
              />

              {/* 下方：study 3.0 纯实底工作检查器卡片（工具调用 ↔ 后台进程 ↔ 运行日志） */}
              <div key={selectedSession.id} className="ws-terminal-wrap st-stage-in">
                <div className="ws-terminal">
                  <div className="ws-terminal__bar">
                    <div className="nx-row" style={{ gap: 12 }}>
                      <Segmented
                        value={inspectorTab}
                        onChange={(next) => {
                          if (
                            next === "jobs" &&
                            sessionAllJobs.length === 0 &&
                            bgJobs.length > 0
                          ) {
                            setJobsScope("global");
                          }
                          setInspectorTab(next as InspectorTab);
                        }}
                        options={[
                          {
                            value: "tools",
                            label: `工具调用 (${visibleToolCalls.length})`,
                          },
                          {
                            value: "jobs",
                            label: `后台进程 (${jobsScope === "global" ? bgJobs.length : sessionLaneJobs.length})`,
                            icon:
                              sessionRunningJobs.length > 0 ||
                              (jobsScope === "global" && globalRunningJobs.length > 0) ? (
                                <span className="ws-term-tab__live-dot" />
                              ) : undefined,
                          },
                          {
                            value: "logs",
                            label: `运行日志 (${structuredTerminalRows.length})`,
                          },
                        ]}
                      />

                      {inspectorTab === "jobs" && (
                        <div className="ws-lvl-pills vgo-fade-in">
                          <button
                            type="button"
                            className={`ws-lvl-pill ${jobsScope === "session" ? "is-active" : ""}`}
                            onClick={() => setJobsScope("session")}
                          >
                            当前会话 ({sessionLaneJobs.length})
                          </button>
                          <button
                            type="button"
                            className={`ws-lvl-pill ${jobsScope === "global" ? "is-active" : ""}`}
                            onClick={() => setJobsScope("global")}
                          >
                            全部节点 ({bgJobs.length})
                          </button>
                        </div>
                      )}

                      {inspectorTab === "logs" && (
                        <div className="ws-lvl-pills vgo-fade-in">
                          {(["ALL", "INFO", "WARN", "ERROR"] as LogLevelFilter[]).map((lvl) => (
                            <button
                              key={lvl}
                              type="button"
                              className={`ws-lvl-pill ${levelFilter === lvl ? "is-active" : ""}`}
                              onClick={() => setLevelFilter(lvl)}
                            >
                              {lvl === "ALL" ? "全部" : lvl}
                            </button>
                          ))}
                        </div>
                      )}
                    </div>

                    <div className="nx-row">
                      {inspectorTab !== "jobs" && (mouseEngaged || !pinnedToBottom) && (
                        <span className="ws-term-paused vgo-fade-in">
                          {mouseEngaged ? "鼠标悬停 · 已暂停滚动" : "已暂停自动跟随"}
                        </span>
                      )}
                      <div className="ws-terminal__filter">
                        <TextInput
                          size="sm"
                          value={logFilter}
                          onChange={(val) => setLogFilter(val)}
                          placeholder={
                            inspectorTab === "tools"
                              ? "筛选工具、路径或命令…"
                              : inspectorTab === "jobs"
                                ? "筛选命令、节点或 PID…"
                                : "筛选日志内容…"
                          }
                          prefix={<IconSearch size={14} />}
                        />
                      </div>
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={logBusy}
                        title="刷新"
                        onClick={() => {
                          void loadAll(true);
                          void loadInspectorData(selectedSession.sids, false);
                        }}
                      >
                        <IconRefresh size={14} className={logBusy ? "is-spinning" : ""} />
                      </Button>
                    </div>
                  </div>

                  {selectedSession.subagents.length > 0 && (
                    <div className="ws-agent-lanes" role="toolbar" aria-label="主控与子代理泳道筛选">
                      <button
                        type="button"
                        className={`ws-lane-pill ${effectiveAgentFilter === "ALL" ? "is-active" : ""}`}
                        onClick={() => setAgentFilter("ALL")}
                      >
                        <IconSubagent size={13} />
                        <span>全部 ({selectedSession.subagents.length + 1})</span>
                      </button>

                      <button
                        type="button"
                        className={`ws-lane-pill ${effectiveAgentFilter === "MAIN" ? "is-active" : ""}`}
                        onClick={() => setAgentFilter("MAIN")}
                      >
                        <span className="ws-lane-pill__dot is-main" />
                        <span>主控</span>
                      </button>

                      {selectedSession.subagents.map((sa) => {
                        const isLaneActive = effectiveAgentFilter === sa.sessionId;
                        const { roleLabel, actionHint } = resolveSubagentDisplay(sa);
                        const elapsed = formatLiveElapsed(computeSubagentElapsedMs(sa), true);

                        return (
                          <div
                            key={sa.sessionId}
                            className={`ws-lane-pill ws-lane-pill--sub hue-${sa.colorIndex} ${
                              isLaneActive ? "is-active" : ""
                            }`}
                          >
                            <button
                              type="button"
                              className="ws-lane-pill__btn"
                              title={
                                actionHint
                                  ? `子代理 #${sa.index} (${sa.shortId})\n${actionHint}`
                                  : `子代理 #${sa.index} (${sa.shortId})`
                              }
                              onClick={() =>
                                setAgentFilter((prev) =>
                                  prev === sa.sessionId ? "ALL" : sa.sessionId
                                )
                              }
                            >
                              <span
                                className={`ws-subagent-dot hue-${sa.colorIndex} ${
                                  sa.active ? "is-active" : ""
                                }`}
                              />
                              <span className="ws-lane-pill__name">
                                #{sa.index} {roleLabel}
                              </span>
                              <span className="ws-lane-pill__time">{elapsed}</span>
                            </button>
                            {sa.active && (
                              <button
                                type="button"
                                className="ws-lane-pill__kill"
                                disabled={busySid === sa.sessionId}
                                title={`中断子代理 #${sa.index} (${sa.shortId}) 的连接`}
                                onClick={(e) => {
                                  void handleTerminateSubagent(sa, e);
                                }}
                              >
                                <IconX size={12} />
                              </button>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}

                  <div
                    className="ws-term-viewport-wrap"
                    onMouseEnter={() => setMouseInTerminal(true)}
                    onMouseLeave={() => setMouseInTerminal(false)}
                    onPointerDown={() => setPointerDownInTerminal(true)}
                  >
                    {inspectorTab === "tools" ? (
                      visibleToolCalls.length === 0 ? (
                        <div className="ws-term-empty">
                          {effectiveAgentFilter !== "ALL"
                            ? "该代理泳道暂无匹配的工具调用记录；可切回「全部」查看完整协作时间线。"
                            : "暂无工具调用记录；当 AI 调用读写、搜索或命令工具后，每条命令会以独立起止行展示在这里。"}
                        </div>
                      ) : (
                        <div
                          ref={termViewportRef}
                          className="ws-tool-feed"
                          onScroll={handleTerminalScroll}
                          onWheel={handleTerminalWheel}
                        >
                          {visibleToolCalls.map((tc) => {
                            const isOpen = !!expandedCards[tc.id];
                            const isErr = tc.status === "error" || tc.isError;
                            const isRunning = tc.status === "running";
                            const durText = isRunning ? "执行中…" : formatDuration(tc.durationMs);
                            const msTone =
                              tc.durationMs === undefined
                                ? ""
                                : tc.durationMs < 120
                                  ? "is-fast"
                                  : tc.durationMs < 1500
                                    ? "is-mid"
                                    : "is-slow";
                            const tcSub =
                              selectedSession.subagents.length > 0
                                ? subagentLookup.get(tc.sessionId) ?? subagentLookup.get(tc.sid)
                                : undefined;
                            const tcSubRole = tcSub
                              ? resolveSubagentDisplay(tcSub.sa).roleLabel
                              : "";

                            return (
                              <div
                                key={tc.id}
                                className={[
                                  "ws-tool-card",
                                  isErr ? "is-error" : "",
                                  isRunning ? "is-running" : "",
                                ]
                                  .filter(Boolean)
                                  .join(" ")}
                              >
                                <button
                                  type="button"
                                  className="ws-tool-card__head"
                                  onClick={() =>
                                    setExpandedCards((prev) => ({
                                      ...prev,
                                      [tc.id]: !prev[tc.id],
                                    }))
                                  }
                                >
                                  <span
                                    className={`ws-tool-status ${
                                      isRunning ? "is-running" : isErr ? "is-error" : "is-ok"
                                    }`}
                                  >
                                    {isRunning ? "●" : isErr ? "✕" : "✓"}
                                  </span>
                                  <span className="ws-tool-time">
                                    {formatHHMMSS(tc.startedAt)}
                                  </span>
                                  <span className={`ws-tool-chip ${toolCategoryClass(tc.tool)}`}>
                                    {tc.tool}
                                  </span>
                                  <span className="ws-tool-summary">
                                    {summarizeToolArgs(tc.tool, tc.args)}
                                  </span>
                                  <span className="ws-tool-meta">
                                    {selectedSession.subagents.length > 0 &&
                                      (tcSub ? (
                                        <span
                                          className={`ws-agent-tag hue-${tcSub.sa.colorIndex}`}
                                          title={`子代理 #${tcSub.sa.index} (${tcSub.sa.shortId})`}
                                        >
                                          #{tcSub.sa.index} {tcSubRole}
                                        </span>
                                      ) : (
                                        <span className="ws-agent-tag is-main">主控</span>
                                      ))}
                                    {durText && (
                                      <span className={`ws-tool-ms ${msTone}`}>{durText}</span>
                                    )}
                                    <span className={`ws-tool-chev ${isOpen ? "is-open" : ""}`}>
                                      <IconChevronDown size={14} />
                                    </span>
                                  </span>
                                </button>

                                <Collapse open={isOpen}>
                                  <div className="ws-tool-card__body">
                                    <div className="ws-tool-timeline">
                                      <span>▶ 开始 {formatHHMMSS(tc.startedAt)}</span>
                                      {tc.endedAt && (
                                        <span>
                                          → {isErr ? "✕ 失败" : "✓ 完成"}{" "}
                                          {formatHHMMSS(tc.endedAt)}
                                        </span>
                                      )}
                                      {tc.durationMs !== undefined && (
                                        <span>· 耗时 {formatDuration(tc.durationMs)}</span>
                                      )}
                                      <span>· sid={tc.sid}</span>
                                      {tc.upstreamId && <span>· upstream={tc.upstreamId}</span>}
                                    </div>

                                    <div className="ws-tool-panes">
                                      <div className="ws-tool-pane">
                                        <div className="ws-tool-pane__head">
                                          <span>
                                            原始参数 (Arguments)
                                            {tc.argsTruncated ? " · 已截断至 4KB" : ""}
                                          </span>
                                          <button
                                            type="button"
                                            className={`ws-tool-pane__copy ${copiedKey === `tc-args-${tc.id}` ? "is-copied" : ""}`.trim()}
                                            onClick={() =>
                                              void copyText(
                                                tc.args,
                                                "已复制调用参数",
                                                `tc-args-${tc.id}`
                                              )
                                            }
                                          >
                                            {copiedKey === `tc-args-${tc.id}` ? (
                                              <IconCheck size={12} />
                                            ) : (
                                              <IconCopy size={12} />
                                            )}
                                            {copiedKey === `tc-args-${tc.id}` ? "已复制" : "复制"}
                                          </button>
                                        </div>
                                        <pre className="ws-tool-pane__pre">{tc.args || "{}"}</pre>
                                      </div>

                                      <div className={`ws-tool-pane ${isErr ? "is-err" : ""}`}>
                                        <div className="ws-tool-pane__head">
                                          <span>
                                            {isRunning
                                              ? "等待返回…"
                                              : isErr
                                                ? "错误返回 (Error)"
                                                : "返回结果 (Result)"}
                                            {tc.resultTruncated ? " · 已截断至 4KB" : ""}
                                          </span>
                                          {tc.resultPreview && (
                                            <button
                                              type="button"
                                              className={`ws-tool-pane__copy ${copiedKey === `tc-res-${tc.id}` ? "is-copied" : ""}`.trim()}
                                              onClick={() =>
                                                void copyText(
                                                  tc.resultPreview ?? "",
                                                  "已复制返回结果",
                                                  `tc-res-${tc.id}`
                                                )
                                              }
                                            >
                                              {copiedKey === `tc-res-${tc.id}` ? (
                                                <IconCheck size={12} />
                                              ) : (
                                                <IconCopy size={12} />
                                              )}
                                              {copiedKey === `tc-res-${tc.id}` ? "已复制" : "复制"}
                                            </button>
                                          )}
                                        </div>
                                        <pre className="ws-tool-pane__pre">
                                          {isRunning
                                            ? "命令正在执行中…"
                                            : tc.resultPreview || "(无文本输出)"}
                                        </pre>
                                      </div>
                                    </div>
                                  </div>
                                </Collapse>
                              </div>
                            );
                          })}
                        </div>
                      )
                    ) : inspectorTab === "jobs" ? (
                      renderJobsFeed(
                        visibleInspectorJobs,
                        jobsScope === "session" && bgJobs.length > 0 ? (
                          <span>
                            当前会话暂无匹配的后台进程（全部节点共有 {bgJobs.length} 条记录，可切换至{" "}
                            <button
                              type="button"
                              className="ws-inline-switch-link"
                              onClick={() => setJobsScope("global")}
                            >
                              全部节点
                            </button>{" "}
                            查看）。
                          </span>
                        ) : effectiveAgentFilter !== "ALL" && sessionAllJobs.length > 0 ? (
                          "该代理泳道暂无后台进程；可切回「全部」查看会话内其他进程。"
                        ) : (
                          "暂无后台进程；当 AI 启动长耗时任务或前台命令超过默认超时自动转入后台时，进程与实时输出流会展示在这里。"
                        ),
                        jobsScope === "global"
                      )
                    ) : structuredTerminalRows.length === 0 ? (
                      <div className="ws-term-empty">暂无匹配的运行日志记录。</div>
                    ) : (
                      <div
                        ref={termViewportRef}
                        className="ws-log-stream"
                        onScroll={handleTerminalScroll}
                        onWheel={handleTerminalWheel}
                      >
                        {structuredTerminalRows.map((row) => {
                          const evt = eventDisplay(row.event);
                          const lvlLower = row.level.toLowerCase();
                          return (
                            <div key={row.key} className={`ws-log-line lvl-${lvlLower}`}>
                              <span className="ws-log-time" title={row.fullTimestamp}>
                                {row.shortTime}
                              </span>
                              <span>
                                <span className={`ws-log-lvl is-${lvlLower}`}>{row.level}</span>
                              </span>
                              <span className={`ws-log-evt ${evt.cls}`} title={row.event}>
                                {evt.text}
                              </span>
                              <span className="ws-log-msg">
                                {renderColoredKeyValues(row.rest)}
                              </span>
                            </div>
                          );
                        })}
                      </div>
                    )}

                    {inspectorTab !== "jobs" && !pinnedToBottom && (
                      <button
                        type="button"
                        className="ws-jump-latest vgo-fade-in"
                        onClick={scrollToLatest}
                      >
                        <IconChevronDown size={14} />
                        <span>回到底部跟随</span>
                      </button>
                    )}
                  </div>
                </div>
              </div>
            </div>
          ) : activeWorkspaceFolderId ? (
            <div className="st-page-container">
              <PageHead
                fused
                meta={
                  <>
                    <h2 className="st-page-head__title">
                      {selectedWorkspaceProject
                        ? projectDisplayName(selectedWorkspaceProject)
                        : "默认工作区"}
                    </h2>
                    {selectedWorkspaceProject && <CodeTag>{selectedWorkspaceProject.id}</CodeTag>}
                    <CodeTag
                      title="点击复制工作路径"
                      onClick={() =>
                        void copyText(
                          formatPath(
                            selectedWorkspaceProject ? selectedWorkspaceProject.path : defaultRoot
                          ),
                          "已复制工作路径"
                        )
                      }
                    >
                      <IconFolder size={13} />
                      <span>
                        {selectedWorkspaceProject
                          ? formatPath(selectedWorkspaceProject.path)
                          : formatPath(defaultRoot) || "-"}
                      </span>
                    </CodeTag>
                  </>
                }
                actions={
                  <>
                    {globalRunningJobs.length > 0 && (
                      <button
                        type="button"
                        className="ws-live-jobs-pill"
                        title="存在正在后台运行的进程，点击查看实时输出流"
                        onClick={() => jumpToRunningJobs(true)}
                      >
                        <span className="ws-live-jobs-pill__dot" />
                        <IconActivity size={13} />
                        <span>{globalRunningJobs.length} 个后台进程</span>
                        <span className="ws-live-jobs-pill__timer">
                          {formatLiveElapsed(longestGlobalRunningMs, true)}
                        </span>
                      </button>
                    )}
                    {selectedWorkspaceProject && (
                      <>
                        <Button onClick={() => openEditProject(selectedWorkspaceProject)}>
                          <IconEdit size={15} />
                          编辑
                        </Button>
                        <Button
                          variant="ghost"
                          className="vgo-btn--hover-danger"
                          onClick={() => setDeleteConfirm(selectedWorkspaceProject)}
                        >
                          <IconTrash size={15} />
                          删除
                        </Button>
                      </>
                    )}
                    <Button
                      variant="primary"
                      onClick={() => openNewChatView(selectedWorkspaceProject)}
                    >
                      <IconCompose size={15} />
                      新建会话
                    </Button>
                  </>
                }
              />

              <div key={`ws-${activeWorkspaceFolderId}`} className="st-stage-body st-stage-in">
                <TableCard fusedTop>
                  {activeWorkspaceChildren.length === 0 ? (
                    <EmptyState
                      icon={<IconMessage size={20} />}
                      title="该工作区暂无会话"
                      desc="点击右上角「新建会话」复制绑定指令，粘贴到网页 AI 对话框即可在此目录开始工作。"
                      action={
                        <Button
                          size="sm"
                          variant="primary"
                          onClick={() => openNewChatView(selectedWorkspaceProject)}
                        >
                          <IconCompose size={14} />
                          新建会话
                        </Button>
                      }
                    />
                  ) : (
                    <div className="st-table-wrap">
                      <table className="st-table">
                        <thead>
                          <tr>
                            <th>会话名称</th>
                            <th>连接状态</th>
                            <th>并行子代理</th>
                            <th>关联平台</th>
                            <th className="is-right">最近活跃</th>
                          </tr>
                        </thead>
                        <tbody>
                          {activeWorkspaceChildren.map((s) => {
                            const prov = providerDisplayLabel(s.webProvider, s.clientName);
                            const runningSubs = s.subagents.filter((sa) => sa.active).length;
                            const enterSession = () => {
                              setMainView("workspace");
                              setSelection({ kind: "session", id: s.id });
                            };
                            return (
                              <tr
                                key={s.id}
                                tabIndex={0}
                                className="is-clickable"
                                onClick={enterSession}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter" || e.key === " ") {
                                    e.preventDefault();
                                    enterSession();
                                  }
                                }}
                                onContextMenu={(e) =>
                                  openContextMenu(e, { x: 0, y: 0, kind: "session", session: s })
                                }
                              >
                                <td>
                                  <span className="nx-strong">{resolveSessionTitle(s)}</span>
                                </td>
                                <td>
                                  <StatusIndicator
                                    tone={s.active ? "success" : "neutral"}
                                    label={s.active ? "活跃" : "休眠"}
                                  />
                                </td>
                                <td>
                                  {s.subagents.length > 0 ? (
                                    <Badge tone={runningSubs > 0 ? "brand" : "neutral"}>
                                      {runningSubs > 0
                                        ? `${runningSubs} / ${s.subagents.length} 运行中`
                                        : `${s.subagents.length} 个记录`}
                                    </Badge>
                                  ) : (
                                    <span className="nx-muted">-</span>
                                  )}
                                </td>
                                <td>
                                  <Badge>{prov.label}</Badge>
                                </td>
                                <td className="is-right">
                                  <span className="nx-muted">{formatRelativeTime(s.lastSeen)}</span>
                                </td>
                              </tr>
                            );
                          })}
                        </tbody>
                      </table>
                    </div>
                  )}
                </TableCard>
              </div>
            </div>
          ) : null}
      </main>

      {/* 右键 / ⋯ 悬浮菜单（Portal 挂载到 document.body，支持 study 同款缩放淡入退场与真毛玻璃） */}
      {ctxPresence.mounted &&
        lastCtxMenuRef.current &&
        (() => {
          const activeMenu = ctxMenu ?? lastCtxMenuRef.current!;
          return createPortal(
            <div
              ref={menuRef}
              data-state={clampedPos ? ctxPresence.state : "measuring"}
              className="ws-ctx-menu"
              style={{
                left: clampedPos ? clampedPos.left : activeMenu.x,
                top: clampedPos ? clampedPos.top : activeMenu.y,
                visibility: clampedPos ? "visible" : "hidden",
              }}
              role="menu"
              onClick={(e) => e.stopPropagation()}
              onContextMenu={(e) => e.preventDefault()}
            >
              {activeMenu.kind === "default_workspace" && (
                <>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      openNewChatView(null);
                      setCtxMenu(null);
                    }}
                  >
                    <IconCompose size={15} />
                    <span>在此新建会话</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      void copyText(buildNewDefaultChatPrompt(), "已复制新建会话指令");
                      setCtxMenu(null);
                    }}
                  >
                    <IconCopy size={15} />
                    <span>复制新建会话指令</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    disabled={!defaultRoot}
                    onClick={() => {
                      void copyText(formatPath(defaultRoot), "已复制工作路径");
                      setCtxMenu(null);
                    }}
                  >
                    <IconFolder size={15} />
                    <span>复制工作路径</span>
                  </button>
                </>
              )}

              {activeMenu.kind === "project" && (
                <>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      openNewChatView(activeMenu.project);
                      setCtxMenu(null);
                    }}
                  >
                    <IconCompose size={15} />
                    <span>在此新建会话</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      void copyText(
                        buildNewProjectChatPrompt(activeMenu.project),
                        `已复制「${projectDisplayName(activeMenu.project)}」新建会话指令`
                      );
                      setCtxMenu(null);
                    }}
                  >
                    <IconCopy size={15} />
                    <span>复制新建会话指令</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      void copyText(formatPath(activeMenu.project.path), "已复制工作路径");
                      setCtxMenu(null);
                    }}
                  >
                    <IconFolder size={15} />
                    <span>复制工作路径</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      void copyText(activeMenu.project.id, "已复制项目 ID");
                      setCtxMenu(null);
                    }}
                  >
                    <IconLink size={15} />
                    <span>复制项目 ID</span>
                  </button>
                  <div className="ws-ctx-sep" role="separator" />
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      openEditProject(activeMenu.project);
                      setCtxMenu(null);
                    }}
                  >
                    <IconEdit size={15} />
                    <span>编辑项目</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item is-danger"
                    onClick={() => {
                      setDeleteConfirm(activeMenu.project);
                      setCtxMenu(null);
                    }}
                  >
                    <IconTrash size={15} />
                    <span>删除项目</span>
                  </button>
                </>
              )}

              {activeMenu.kind === "session" && (
                <>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      togglePinSession(activeMenu.session);
                      setCtxMenu(null);
                    }}
                  >
                    <IconPin size={15} />
                    <span>{isSessionPinned(activeMenu.session) ? "取消置顶" : "置顶会话"}</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      openRenameSession(activeMenu.session);
                      setCtxMenu(null);
                    }}
                  >
                    <IconEdit size={15} />
                    <span>重命名会话</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      void openWebLinkModal(activeMenu.session);
                      setCtxMenu(null);
                    }}
                  >
                    <IconLink size={15} />
                    <span>关联网页会话链接</span>
                  </button>
                  <div className="ws-ctx-sep" role="separator" />
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      const proj = activeMenu.session.targetId
                        ? targetMap.get(activeMenu.session.targetId) ?? null
                        : null;
                      void copyText(
                        buildBindSessionPrompt(activeMenu.session, proj),
                        "已复制绑定此会话指令"
                      );
                      setCtxMenu(null);
                    }}
                  >
                    <IconCopy size={15} />
                    <span>复制绑定此会话指令</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      void copyText(
                        resolveSessionWorkspacePath(activeMenu.session),
                        "已复制工作路径"
                      );
                      setCtxMenu(null);
                    }}
                  >
                    <IconFolder size={15} />
                    <span>复制工作路径</span>
                  </button>
                  <div className="ws-ctx-sep" role="separator" />
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item is-danger"
                    onClick={() => {
                      void handleArchiveSession(activeMenu.session);
                      setCtxMenu(null);
                    }}
                  >
                    <IconArchive size={15} />
                    <span>归档并断开</span>
                  </button>
                </>
              )}

              {activeMenu.kind === "blank" && (
                <>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      openNewChatView(null);
                      setCtxMenu(null);
                    }}
                  >
                    <IconCompose size={15} />
                    <span>新聊天</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      openCreateProject();
                      setCtxMenu(null);
                    }}
                  >
                    <IconFolderPlus size={15} />
                    <span>新建项目</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ws-ctx-item"
                    onClick={() => {
                      setFocusActive((v) => !v);
                      setCtxMenu(null);
                    }}
                  >
                    <IconFilter size={15} />
                    <span>{focusActive ? "显示全部会话" : "仅看活跃 AI"}</span>
                  </button>
                </>
              )}
            </div>,
            document.body
          );
        })()}

      {/* 关联网页会话链接与 ID 弹窗 */}
      <Modal
        open={webLinkModal.open}
        title="关联网页会话直达链接"
        onClose={() =>
          setWebLinkModal({ open: false, session: null, webUrl: "", webChatId: "", saving: false })
        }
        footer={
          <>
            <Button
              onClick={() =>
                setWebLinkModal({
                  open: false,
                  session: null,
                  webUrl: "",
                  webChatId: "",
                  saving: false,
                })
              }
            >
              取消
            </Button>
            <Button variant="primary" disabled={webLinkModal.saving} onClick={handleSaveWebLink}>
              <IconCheck size={16} />
              {webLinkModal.saving ? "保存中…" : "保存关联"}
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!webLinkModal.saving) void handleSaveWebLink();
          }}
        >
          <div className="vgo-field">
            <label className="vgo-field-label" htmlFor="web-link-url-input">
              网页对话地址（支持 Gemini / ChatGPT / Claude 或任意网页会话链接）
            </label>
            <TextInput
              id="web-link-url-input"
              autoFocus
              selectOnFocus
              mono
              value={webLinkModal.webUrl}
              onChange={(val) => setWebLinkModal((prev) => ({ ...prev, webUrl: val }))}
              placeholder="https://gemini.google.com/app/..."
            />
          </div>
          <div className="vgo-field">
            <label className="vgo-field-label" htmlFor="web-link-id-input">
              网页会话短 ID（可选，留空将从链接自动提取）
            </label>
            <TextInput
              id="web-link-id-input"
              mono
              value={webLinkModal.webChatId}
              onChange={(val) => setWebLinkModal((prev) => ({ ...prev, webChatId: val }))}
              placeholder="例如：0d6485bb52cf5321"
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      {/* 重命名会话弹窗 */}
      <Modal
        open={renameModal.open}
        title="重命名会话"
        onClose={() => setRenameModal({ open: false, session: null, value: "" })}
        footer={
          <>
            <Button onClick={() => setRenameModal({ open: false, session: null, value: "" })}>
              取消
            </Button>
            <Button variant="primary" onClick={handleSaveRename}>
              <IconCheck size={16} />
              保存
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            handleSaveRename();
          }}
        >
          <div className="vgo-field">
            <label className="vgo-field-label" htmlFor="rename-session-input">
              会话名称
            </label>
            <TextInput
              id="rename-session-input"
              autoFocus
              selectOnFocus
              value={renameModal.value}
              onChange={(val) => setRenameModal((prev) => ({ ...prev, value: val }))}
              placeholder="例如：重构项目会话侧边栏"
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      {/* 新建 / 编辑项目弹窗 */}
      <Modal
        open={projectModal.open}
        title={projectModal.editingId ? "编辑项目" : "新建项目"}
        onClose={() => setProjectModal((prev) => ({ ...prev, open: false }))}
        footer={
          <>
            <Button onClick={() => setProjectModal((prev) => ({ ...prev, open: false }))}>取消</Button>
            <Button variant="primary" disabled={projectModal.saving} onClick={handleSaveProject}>
              {projectModal.saving ? "保存中…" : projectModal.editingId ? "保存" : "创建项目"}
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!projectModal.saving) void handleSaveProject();
          }}
        >
          {(remoteNodes.length > 0 || projectModal.nodeId !== "local") && (
            <div className="vgo-field">
              <label className="vgo-field-label">所在设备节点</label>
              <Select
                value={projectModal.nodeId}
                onChange={(nextNodeId) =>
                  setProjectModal((prev) => ({
                    ...prev,
                    nodeId: nextNodeId,
                  }))
                }
                options={[
                  { value: "local", label: "本机主控 (local)", hint: "进程内直连" },
                  ...remoteNodes.map((n) => ({
                    value: n.id,
                    label: `${n.label || n.id} (${n.id})`,
                    hint: n.online ? "在线" : "离线",
                  })),
                  ...(projectModal.nodeId !== "local" && !nodeMap.has(projectModal.nodeId)
                    ? [
                        {
                          value: projectModal.nodeId,
                          label: `${projectModal.nodeId} (已移除节点)`,
                          hint: "不可用",
                        },
                      ]
                    : []),
                ]}
              />
            </div>
          )}

          <div className="vgo-field">
            <label className="vgo-field-label" htmlFor="project-path-input">
              {projectModal.nodeId === "local" ? "本地目录路径" : "远端节点目录路径"}
            </label>
            <div className="nx-row" style={{ flexWrap: "nowrap" }}>
              <div className="nx-flex-1">
                <TextInput
                  id="project-path-input"
                  autoFocus
                  mono
                  value={projectModal.path}
                  onChange={(val) => setProjectModal((prev) => ({ ...prev, path: val }))}
                  placeholder={
                    projectModal.nodeId === "local"
                      ? "D:/Github/my-project"
                      : "/Users/dev/my-project 或 D:/Workspace/app"
                  }
                />
              </div>
              <Button onClick={pickDirectory}>浏览</Button>
            </div>
          </div>

          <div className="vgo-field">
            <label className="vgo-field-label" htmlFor="project-label-input">
              项目名称（可选）
            </label>
            <TextInput
              id="project-label-input"
              value={projectModal.label}
              onChange={(val) => setProjectModal((prev) => ({ ...prev, label: val }))}
              placeholder={inferredModalPlaceholder}
            />
          </div>

          {projectModal.editingId && (
            <div className="nx-row-between">
              <span className="nx-muted">项目唯一 ID</span>
              <span className="nx-mono nx-muted">{projectModal.editingId}</span>
            </div>
          )}
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <RemoteDirBrowserModal
        open={remoteBrowseOpen}
        nodeId={projectModal.nodeId || "local"}
        nodeLabel={
          projectModal.nodeId === "local"
            ? "本机主控 (local)"
            : nodeMap.get(projectModal.nodeId)?.label || projectModal.nodeId
        }
        initialPath={projectModal.path}
        onSelect={(picked) =>
          setProjectModal((prev) => ({
            ...prev,
            path: picked,
            label: prev.label.trim() ? prev.label : inferProjectName(picked),
          }))
        }
        onClose={() => setRemoteBrowseOpen(false)}
      />

      {/* 删除项目确认 */}
      <ConfirmDialog
        open={Boolean(deleteConfirm)}
        danger
        title="删除项目"
        message={
          deleteConfirm
            ? `确定删除项目「${projectDisplayName(deleteConfirm)}」吗？本地目录与文件不会被删除。`
            : ""
        }
        confirmLabel="删除"
        onConfirm={handleDeleteProject}
        onCancel={() => setDeleteConfirm(null)}
      />
    </div>
  );
}
