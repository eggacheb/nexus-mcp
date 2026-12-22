import type { SessionItem } from "../../lib/api";

export function hasExplicitWebTitle(s: SessionItem): boolean;
export function isExplicitSubagentItem(s: SessionItem): boolean;
export function isEmptyTransportProbe(s: SessionItem): boolean;
export function hasSessionIdentity(
  s: SessionItem,
  customTitle: string | undefined,
  isPinned: boolean
): boolean;
export function pickClusterMetaSources(nonExplicitMainSessions: SessionItem[]): {
  linkSource: SessionItem | undefined;
  titleSource: SessionItem | undefined;
  webProvider: SessionItem["webProvider"];
};
