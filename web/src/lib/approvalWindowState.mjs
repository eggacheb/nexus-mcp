export const APPROVAL_HIDE_GRACE_MS = 700;

/**
 * 推导审批小窗的三态：
 * - disconnected：任一接口拉取失败或尚未就绪（绝不自动隐藏）
 * - connected_pending：双接口均成功，且至少存在 1 条待审批项或双端计数短暂不一致
 * - connected_empty：双接口均成功且待审批项与状态计数双归零
 */
export function deriveApprovalWindowState({
  statusOk,
  approvalsOk,
  pendingCount,
  statusPendingCount,
}) {
  if (!statusOk || !approvalsOk) {
    return "disconnected";
  }
  if (pendingCount === 0 && statusPendingCount === 0) {
    return "connected_empty";
  }
  return "connected_pending";
}

export function shouldResetApprovalGrace(prevState, nextState) {
  return prevState === "disconnected" && nextState === "connected_empty";
}

export function shouldAutoHideApprovalWindow(state, graceDone, dismissSent) {
  return state === "connected_empty" && Boolean(graceDone) && !dismissSent;
}
