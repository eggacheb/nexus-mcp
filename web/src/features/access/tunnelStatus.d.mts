import type { StatusPayload } from "../../lib/api";

export type TunnelMode = "none" | "relay" | "external" | "quick" | "tailscale" | "named";
export type TunnelTone = "success" | "warning" | "error" | "neutral";
export type TunnelToggleAction = "start" | "stop";

export interface TunnelView {
  mode: TunnelMode;
  state: string;
  publicUrl: string;
  tailscaleApprovalUrl: string;
  tone: TunnelTone;
  label: string;
  shortLabel: string;
  running: boolean;
  canToggle: boolean;
  nextAction: TunnelToggleAction;
  toggleLabel: "启动隧道" | "停止隧道";
}

export function normalizeTunnelMode(mode?: string | null): TunnelMode;
export function deriveTunnelView(status?: StatusPayload | null): TunnelView;
