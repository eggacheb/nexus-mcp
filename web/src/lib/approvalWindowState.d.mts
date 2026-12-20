export type ApprovalWindowConnectionState =
  | "disconnected"
  | "connected_pending"
  | "connected_empty";

export interface ApprovalWindowStateInput {
  statusOk: boolean;
  approvalsOk: boolean;
  pendingCount: number;
  statusPendingCount: number;
}

export const APPROVAL_HIDE_GRACE_MS: number;

export function deriveApprovalWindowState(
  input: ApprovalWindowStateInput
): ApprovalWindowConnectionState;

export function shouldResetApprovalGrace(
  prevState: ApprovalWindowConnectionState,
  nextState: ApprovalWindowConnectionState
): boolean;

export function shouldAutoHideApprovalWindow(
  state: ApprovalWindowConnectionState,
  graceDone: boolean,
  dismissSent: boolean
): boolean;
