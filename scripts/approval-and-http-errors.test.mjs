import test from "node:test";
import assert from "node:assert/strict";

import {
  APPROVAL_HIDE_GRACE_MS,
  deriveApprovalWindowState,
  shouldAutoHideApprovalWindow,
  shouldResetApprovalGrace,
} from "../web/src/lib/approvalWindowState.mjs";
import {
  FOLDER_PICKER_BUSY_PREFIX,
  HttpStatusError,
  isFolderPickerBusyErrorCore,
  parseStatusAndTextCore,
} from "../web/src/lib/httpErrors.mjs";

test("审批小窗三态判定：任一接口失败或未就绪均保持 disconnected 且绝不自动隐藏", () => {
  assert.equal(APPROVAL_HIDE_GRACE_MS, 700);
  assert.equal(
    deriveApprovalWindowState({
      statusOk: false,
      approvalsOk: false,
      pendingCount: 0,
      statusPendingCount: 0,
    }),
    "disconnected"
  );
  assert.equal(
    deriveApprovalWindowState({
      statusOk: true,
      approvalsOk: false,
      pendingCount: 0,
      statusPendingCount: 0,
    }),
    "disconnected"
  );
  assert.equal(
    deriveApprovalWindowState({
      statusOk: false,
      approvalsOk: true,
      pendingCount: 0,
      statusPendingCount: 0,
    }),
    "disconnected"
  );
  assert.equal(shouldAutoHideApprovalWindow("disconnected", true, false), false);
});

test("审批小窗三态判定：双接口成功但计数短暂不一致时归入 connected_pending，仅双归零才归入 connected_empty", () => {
  assert.equal(
    deriveApprovalWindowState({
      statusOk: true,
      approvalsOk: true,
      pendingCount: 0,
      statusPendingCount: 1,
    }),
    "connected_pending"
  );
  assert.equal(
    deriveApprovalWindowState({
      statusOk: true,
      approvalsOk: true,
      pendingCount: 1,
      statusPendingCount: 0,
    }),
    "connected_pending"
  );
  assert.equal(
    deriveApprovalWindowState({
      statusOk: true,
      approvalsOk: true,
      pendingCount: 0,
      statusPendingCount: 0,
    }),
    "connected_empty"
  );
  assert.equal(shouldAutoHideApprovalWindow("connected_pending", true, false), false);
  assert.equal(shouldAutoHideApprovalWindow("connected_empty", false, false), false);
  assert.equal(shouldAutoHideApprovalWindow("connected_empty", true, false), true);
  assert.equal(shouldAutoHideApprovalWindow("connected_empty", true, true), false);
});

test("审批小窗从 disconnected 恢复切入 connected_empty 时必须重置 700ms 宽限期", () => {
  assert.equal(shouldResetApprovalGrace("disconnected", "connected_empty"), true);
  assert.equal(shouldResetApprovalGrace("connected_empty", "connected_empty"), false);
  assert.equal(shouldResetApprovalGrace("disconnected", "connected_pending"), false);
});

test("parseStatusAndTextCore 非 2xx 抛错保留结构化 HTTP status 属性，isFolderPickerBusyErrorCore 双重识别 429 与桌面端忙态", () => {
  let caught = null;
  try {
    parseStatusAndTextCore(429, false, JSON.stringify({ error: "已有目录选择框打开" }));
  } catch (err) {
    caught = err;
  }
  assert.ok(caught instanceof HttpStatusError);
  assert.equal(caught.status, 429);
  assert.equal(caught.message, "已有目录选择框打开");
  assert.equal(isFolderPickerBusyErrorCore(caught), true);

  let caught500 = null;
  try {
    parseStatusAndTextCore(500, false, JSON.stringify({ error: "内部错误" }));
  } catch (err) {
    caught500 = err;
  }
  assert.ok(caught500 instanceof HttpStatusError);
  assert.equal(caught500.status, 500);
  assert.equal(isFolderPickerBusyErrorCore(caught500), false);

  assert.equal(
    isFolderPickerBusyErrorCore(new Error(`${FOLDER_PICKER_BUSY_PREFIX} busy`)),
    true
  );
  assert.equal(isFolderPickerBusyErrorCore(new Error("普通错误")), false);
});
