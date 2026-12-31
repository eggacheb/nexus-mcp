import type { ToolCallRecord } from "../../lib/api";
import type {
  AgentLaneFilter,
  LogLevelFilter,
  LogicalSession,
  StructuredLogRow,
} from "./workspaceTypes";
import { resolveLaneSids } from "./sessionClustering";
import { formatPath, shortSid, summarizeToolArgs } from "./workspaceUtils";

function formatLocalShortDateTime(tsMs: number): string {
  const d = new Date(tsMs);
  if (Number.isNaN(d.getTime())) return "--:--:--";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

const LOG_LINE_RE =
  /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z)\s+\[(DEBUG|INFO|WARN|ERROR)\]\s+\[([^\]]+)\](?:\s+(.*))?$/;
const KV_TOKEN_RE = /([a-zA-Z0-9_]+)=("(?:\\.|[^"\\])*"|\S+)/g;

export interface LogKvSegment {
  text: string;
  key?: string;
  valCls?: string;
}

export function parseRawLogLine(line: string, idx: number): StructuredLogRow {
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
  const fullLocal = d
    ? `${d.toLocaleDateString()} ${d.toTimeString().slice(0, 8)}.${iso.slice(20, 23)}`
    : iso;
  return {
    key: `log-${idx}-${iso}`,
    tsMs,
    fullTimestamp: `${fullLocal} (${iso})`,
    shortTime: tsMs ? formatLocalShortDateTime(tsMs) : iso.slice(11, 19),
    level: lvl as StructuredLogRow["level"],
    event: evt,
    rest: tail,
  };
}

export function parseLogKvSegments(rest: string): LogKvSegment[] {
  if (!rest) return [];
  const segments: LogKvSegment[] = [];
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  KV_TOKEN_RE.lastIndex = 0;

  while ((match = KV_TOKEN_RE.exec(rest)) !== null) {
    if (match.index > lastIndex) {
      segments.push({ text: rest.slice(lastIndex, match.index) });
    }
    const [, k, v] = match;
    let valCls = "ws-kv__v";
    if (k === "tool") valCls += " v-tool";
    else if (k === "path" || k === "cwd" || k === "target" || k === "target_id") {
      valCls += " v-path";
    } else if (k === "cmd" || k === "pattern") valCls += " v-cmd";
    else if (k === "ms") valCls += " v-ms";
    else if (k === "err") valCls += " v-err";
    else if (k === "sid") valCls += " v-sid";

    segments.push({
      key: k,
      valCls,
      text: k === "path" || k === "cwd" ? formatPath(v) : v,
    });
    lastIndex = KV_TOKEN_RE.lastIndex;
  }

  if (lastIndex < rest.length) {
    segments.push({ text: rest.slice(lastIndex) });
  }
  return segments;
}

export function eventDisplay(event: string): { text: string; cls: string } {
  if (event === "tool.start") return { text: "▶ tool.start", cls: "evt-start" };
  if (event === "tool.ok") return { text: "✓ tool.ok", cls: "evt-ok" };
  if (event === "tool.err") return { text: "✕ tool.err", cls: "evt-err" };
  if (event.startsWith("session.") || event.startsWith("sse.")) {
    return { text: `● ${event}`, cls: "evt-sess" };
  }
  return { text: event, cls: "evt-other" };
}

export function buildVisibleToolCalls(opts: {
  selectedSession: LogicalSession | null;
  toolCalls: ToolCallRecord[];
  logsText: string;
  logFilter: string;
  effectiveAgentFilter: AgentLaneFilter;
}): ToolCallRecord[] {
  const { selectedSession, toolCalls, logsText, logFilter, effectiveAgentFilter } = opts;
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

  let laneFiltered = list;
  if (effectiveAgentFilter !== "ALL") {
    const laneSids = resolveLaneSids(selectedSession, effectiveAgentFilter);
    const laneFull = new Set(laneSids);
    const laneShort = new Set(laneSids.map(shortSid));
    laneFiltered = list.filter((c) => {
      const raw = c.sessionId || c.sid;
      if (!raw) return effectiveAgentFilter === "MAIN";
      return laneFull.has(raw) || laneShort.has(shortSid(raw));
    });
  }

  const filtered = kw
    ? laneFiltered.filter(
        (c) =>
          (c.tool ?? "").toLowerCase().includes(kw) ||
          (typeof c.args === "string" ? c.args : "").toLowerCase().includes(kw) ||
          (c.resultPreview ?? "").toLowerCase().includes(kw)
      )
    : laneFiltered;

  return [...filtered].sort((a, b) => a.startedAt - b.startedAt);
}

export function buildStructuredTerminalRows(opts: {
  selectedSession: LogicalSession | null;
  logsText: string;
  toolCalls: ToolCallRecord[];
  logFilter: string;
  levelFilter: LogLevelFilter;
  effectiveAgentFilter: AgentLaneFilter;
}): StructuredLogRow[] {
  const {
    selectedSession,
    logsText,
    toolCalls,
    logFilter,
    levelFilter,
    effectiveAgentFilter,
  } = opts;
  if (!selectedSession) return [];
  const kw = logFilter.trim().toLowerCase();
  const activeLaneSids = resolveLaneSids(selectedSession, effectiveAgentFilter);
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

  if (!hasNativeToolStart && toolCalls.length > 0) {
    const ownedFull = new Set(selectedSession.sids);
    const ownedShort = new Set(selectedSession.sids.map((sid) => shortSid(sid)));
    const laneFull = effectiveAgentFilter === "ALL" ? null : new Set(activeLaneSids);
    const laneShort = effectiveAgentFilter === "ALL" ? null : new Set(prefixes);
    for (const tc of toolCalls) {
      if (
        !ownedFull.has(tc.sessionId) &&
        !ownedFull.has(tc.sid) &&
        !ownedShort.has(shortSid(tc.sessionId)) &&
        !ownedShort.has(shortSid(tc.sid))
      ) {
        continue;
      }
      if (laneFull && laneShort) {
        const raw = tc.sessionId || tc.sid;
        if (!raw) {
          if (effectiveAgentFilter !== "MAIN") continue;
        } else if (!laneFull.has(raw) && !laneShort.has(shortSid(raw))) {
          continue;
        }
      }
      const d = new Date(tc.startedAt);
      const iso = Number.isNaN(d.getTime()) ? "" : d.toISOString();
      const shortSummary = summarizeToolArgs(tc.tool, tc.args).slice(0, 100);
      matchedRows.push({
        key: `synth-start-${tc.id}`,
        tsMs: tc.startedAt,
        fullTimestamp: iso
          ? `${d.toLocaleDateString()} ${d.toTimeString().slice(0, 8)} (${iso})`
          : "",
        shortTime: formatLocalShortDateTime(tc.startedAt),
        level: "INFO",
        event: "tool.start",
        rest: `sid=${tc.sid} tool=${tc.tool}${shortSummary ? ` target="${shortSummary.replace(/"/g, "'")}"` : ""}`,
      });
    }
    matchedRows.sort((a, b) => a.tsMs - b.tsMs);
  }

  return matchedRows.filter((row) => {
    if (levelFilter !== "ALL" && row.level !== levelFilter) return false;
    if (
      kw &&
      !`${row.shortTime} ${row.level} ${row.event} ${row.rest}`.toLowerCase().includes(kw)
    ) {
      return false;
    }
    return true;
  });
}
