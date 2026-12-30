import type React from "react";
import type { ThemeMode } from "../../design/theme";
import { DEFAULT_CONNECTOR_MENTION } from "../../lib/connectorMention.mjs";
import type {
  StatusPayload,
  TargetItem,
  WebSessionProvider,
} from "../../lib/api";

export const DEFAULT_WORKSPACE_ID = "__default__";
export const DEFAULT_MENTION = DEFAULT_CONNECTOR_MENTION;
export const MAX_VISIBLE_CHILDREN = 5;
export const SESSION_MERGE_GAP_MS = 30 * 60 * 1000;
export const SUBAGENT_BURST_WINDOW_MS = 20 * 1000;
export const MAX_CLIENT_JOB_STREAM_CHARS = 360_000;
export const PINNED_STORAGE_KEY = "nexus.pinnedSessions.v1";
export const TITLES_STORAGE_KEY = "nexus.sessionTitles.v1";

export type MainView = "workspace" | "jobs" | "history" | "dashboard" | "settings";
export type HistorySubTab = "sessions" | "agents" | "tools" | "jobs";
export type SettingsSubTab =
  | "nodes"
  | "access"
  | "tenants"
  | "advanced"
  | "policy"
  | "upstreams"
  | "logs"
  | "userscript";
export type InspectorTab = "tools" | "jobs" | "logs";
export type JobsScopeMode = "session" | "global";
export type AgentLaneFilter = "ALL" | "MAIN" | string;
export type LogLevelFilter = "ALL" | "INFO" | "WARN" | "ERROR";
export type SessionLifecycleStatus = "active" | "dormant" | "ended" | "archived";

export const HISTORY_TAB_ORDER: readonly HistorySubTab[] = [
  "sessions",
  "agents",
  "tools",
  "jobs",
];

export const SETTINGS_TAB_ORDER: readonly SettingsSubTab[] = [
  "access",
  "nodes",
  "policy",
  "advanced",
  "upstreams",
  "userscript",
  "tenants",
  "logs",
];

export const INSPECTOR_TAB_ORDER: readonly InspectorTab[] = [
  "tools",
  "jobs",
  "logs",
];

export const SETTINGS_TABS: { value: SettingsSubTab; label: string }[] = [
  { value: "access", label: "连接与接入" },
  { value: "nodes", label: "我的设备" },
  { value: "policy", label: "命令闸门" },
  { value: "advanced", label: "运行参数" },
  { value: "upstreams", label: "上游 MCP" },
  { value: "userscript", label: "油猴脚本" },
  { value: "tenants", label: "账号管理" },
  { value: "logs", label: "服务日志" },
];

export interface SubagentMember {
  sessionId: string;
  primarySid: string;
  sids: string[];
  shortId: string;
  index: number;
  active: boolean;
  createdAt: number;
  startedAt: number;
  lastSeen: number;
  status: string;
  toolCallCount: number;
  runningCalls?: number;
  errorCount: number;
  agentRole?: string;
  colorIndex: number;
}

export interface LogicalSession {
  id: string;
  primarySid: string;
  sids: string[];
  allSids: string[];
  mainSids: string[];
  subagents: SubagentMember[];
  targetId: string | null;
  active: boolean;
  archived: boolean;
  archivedAt?: number | null;
  pinned: boolean;
  lifecycleStatus: SessionLifecycleStatus;
  totalToolCalls: number;
  mainToolCalls: number;
  errorCount: number;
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

export interface JobStreamState {
  text: string;
  command?: string;
  nextOffset: number;
  totalBytes: number;
  status: "running" | "exited";
  exitCode?: number | null;
  terminatedReason?: string | null;
  spillCapped: boolean;
  loading: boolean;
  followBottom: boolean;
}

export type Selection =
  | { kind: "compose"; targetId: string | null }
  | { kind: "workspace"; id: string }
  | { kind: "session"; id: string }
  | null;

export type ContextMenuState =
  | { x: number; y: number; menuKey?: string; kind: "default_workspace" }
  | { x: number; y: number; menuKey?: string; kind: "project"; project: TargetItem }
  | { x: number; y: number; menuKey?: string; kind: "session"; session: LogicalSession }
  | { x: number; y: number; menuKey?: string; kind: "blank" }
  | null;

export interface StructuredLogRow {
  key: string;
  tsMs: number;
  fullTimestamp: string;
  shortTime: string;
  level: "DEBUG" | "INFO" | "WARN" | "ERROR";
  event: string;
  rest: string;
}

export interface ProjectModalState {
  open: boolean;
  editingId: string | null;
  nodeId: string;
  path: string;
  label: string;
  saving: boolean;
}

export interface RenameModalState {
  open: boolean;
  session: LogicalSession | null;
  value: string;
}

export interface WebLinkModalState {
  open: boolean;
  session: LogicalSession | null;
  webUrl: string;
  webChatId: string;
  saving: boolean;
}

export interface WorkspacePageProps {
  status: StatusPayload | null;
  svcBusy: boolean;
  onServiceAction: (action: "start" | "stop" | "restart" | "reload") => void;
  onRefreshStatus: (patched?: StatusPayload) => void | Promise<unknown>;
  themeMode: ThemeMode;
  resolvedTheme: "light" | "dark";
  onCycleTheme: (e?: React.MouseEvent<HTMLButtonElement>) => void;
}
