export const DEFAULT_CONNECTOR_MENTION: string;
export const CONNECTOR_MENTION_STORAGE_KEY: string;

export interface SimpleStorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export function normalizeConnectorMention(raw?: string | null): string;
export function loadConnectorMention(storage?: SimpleStorageLike | null): string;
export function saveConnectorMention(
  storage: SimpleStorageLike | null | undefined,
  raw?: string | null
): string;
