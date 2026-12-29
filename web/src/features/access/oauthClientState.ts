import { formatRelativeTime, parseTimestampMs } from "../../lib/api";
import type { OAuthClientItem, OAuthClientUsageState } from "../../lib/api";

const ACTIVE_USE_WINDOW_MS = 10 * 60 * 1000;
const AUTH_CODE_TTL_MS = 5 * 60 * 1000;

export interface ClassifiedOAuthClient {
  raw: OAuthClientItem;
  state: OAuthClientUsageState;
  badgeLabel: string;
  badgeTone: "success" | "neutral" | "warning" | "danger";
  detailText: string;
  tooltipText: string;
  createdAtMs: number;
  lastUsedAtMs: number;
}

export function shortClientId(clientId: string): string {
  const trimmed = clientId.trim();
  if (trimmed.length <= 20) return trimmed;
  return `${trimmed.slice(0, 12)}…${trimmed.slice(-6)}`;
}

export function classifyOAuthClient(
  c: OAuthClientItem,
  nowMs: number
): ClassifiedOAuthClient {
  const createdAtMs = parseTimestampMs(c.createdAt) ?? 0;
  const authorizedAtMs = parseTimestampMs(c.authorizedAt) ?? 0;
  const lastUsedAtMs = parseTimestampMs(c.lastUsedAt) ?? 0;
  const hasActiveToken =
    typeof c.hasActiveToken === "boolean"
      ? c.hasActiveToken
      : (c.activeAccessTokens ?? 0) > 0 || (c.activeRefreshTokens ?? 0) > 0;

  let state: OAuthClientUsageState;
  let reason = c.stateDetail?.trim() || "";

  if (c.usageState) {
    state = c.usageState;
  } else if (hasActiveToken) {
    if (lastUsedAtMs > 0) {
      const legacyOnlyIssued =
        authorizedAtMs === 0 &&
        createdAtMs > 0 &&
        Math.max(0, lastUsedAtMs - createdAtMs) <= 2_000 &&
        nowMs - lastUsedAtMs > 30_000;
      if (legacyOnlyIssued) {
        state = "never_used";
        reason = "已授权，尚未发起调用";
      } else if (nowMs - lastUsedAtMs <= ACTIVE_USE_WINDOW_MS) {
        state = "in_use";
      } else {
        state = "idle";
      }
    } else {
      state = "never_used";
      reason = "已授权，尚未发起调用";
    }
  } else if (c.lastError) {
    state = "failed";
    reason = c.lastError;
  } else if (lastUsedAtMs > 0 || authorizedAtMs > 0) {
    state = "expired";
    reason = "令牌已过期";
  } else if (c.hasPendingCode || (createdAtMs > 0 && nowMs - createdAtMs <= AUTH_CODE_TTL_MS)) {
    state = "never_used";
    reason = c.hasPendingCode ? "等待客户端换取令牌" : "等待浏览器授权";
  } else {
    state = "failed";
    reason = "超时未完成握手";
  }

  const createdText = createdAtMs > 0 ? `${formatRelativeTime(createdAtMs)}注册` : "";
  const usedText = lastUsedAtMs > 0 ? formatRelativeTime(lastUsedAtMs) : "";

  if (state === "in_use") {
    return {
      raw: c,
      state,
      badgeLabel: "活跃",
      badgeTone: "success",
      detailText: usedText || "刚刚",
      tooltipText: [usedText ? `${usedText}活跃` : "正在通信", createdText]
        .filter(Boolean)
        .join(" · "),
      createdAtMs,
      lastUsedAtMs,
    };
  }

  if (state === "idle") {
    return {
      raw: c,
      state,
      badgeLabel: "闲置",
      badgeTone: "neutral",
      detailText: usedText || "—",
      tooltipText: [usedText ? `上次活跃 ${usedText}` : "当前闲置", createdText]
        .filter(Boolean)
        .join(" · "),
      createdAtMs,
      lastUsedAtMs,
    };
  }

  if (state === "never_used") {
    return {
      raw: c,
      state,
      badgeLabel: "未使用",
      badgeTone: "warning",
      detailText: reason || "尚未调用",
      tooltipText: [reason || "尚未发起调用", createdText].filter(Boolean).join(" · "),
      createdAtMs,
      lastUsedAtMs,
    };
  }

  if (state === "expired") {
    return {
      raw: c,
      state,
      badgeLabel: "已过期",
      badgeTone: "neutral",
      detailText: usedText || "已过期",
      tooltipText: [usedText ? `上次活跃 ${usedText}` : "凭证已过期", createdText]
        .filter(Boolean)
        .join(" · "),
      createdAtMs,
      lastUsedAtMs,
    };
  }

  return {
    raw: c,
    state: "failed",
    badgeLabel: "失败",
    badgeTone: "danger",
    detailText: reason || "未完成握手",
    tooltipText: [reason || "未完成握手", createdText].filter(Boolean).join(" · "),
    createdAtMs,
    lastUsedAtMs,
  };
}

export function stateSortRank(st: OAuthClientUsageState): number {
  switch (st) {
    case "in_use":
      return 0;
    case "idle":
      return 1;
    case "never_used":
      return 2;
    case "expired":
      return 3;
    case "failed":
      return 4;
  }
}
