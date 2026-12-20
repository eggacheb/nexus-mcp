export const DEFAULT_CONNECTOR_MENTION = "@Nexus MCP Workspace Hub";
export const CONNECTOR_MENTION_STORAGE_KEY = "nexus_mcp_connector_mention_v1";

export function normalizeConnectorMention(raw) {
  const trimmed = typeof raw === "string" ? raw.trim() : "";
  if (!trimmed || trimmed === "@") {
    return DEFAULT_CONNECTOR_MENTION;
  }
  return trimmed.startsWith("@") ? trimmed : `@${trimmed}`;
}

export function loadConnectorMention(storage) {
  const store =
    storage ?? (typeof localStorage !== "undefined" ? localStorage : null);
  if (!store) return DEFAULT_CONNECTOR_MENTION;
  try {
    const saved = store.getItem(CONNECTOR_MENTION_STORAGE_KEY);
    return normalizeConnectorMention(saved ?? "");
  } catch {
    return DEFAULT_CONNECTOR_MENTION;
  }
}

export function saveConnectorMention(storage, raw) {
  const store =
    storage ?? (typeof localStorage !== "undefined" ? localStorage : null);
  const trimmed = typeof raw === "string" ? raw.trim() : "";
  const isReset = !trimmed || trimmed === "@";
  const normalized = isReset
    ? DEFAULT_CONNECTOR_MENTION
    : normalizeConnectorMention(trimmed);
  if (store) {
    try {
      if (isReset || normalized === DEFAULT_CONNECTOR_MENTION) {
        store.removeItem(CONNECTOR_MENTION_STORAGE_KEY);
      } else {
        store.setItem(CONNECTOR_MENTION_STORAGE_KEY, normalized);
      }
    } catch {
      // ignore storage errors
    }
  }
  return normalized;
}
