import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

import { deriveTunnelView } from "../web/src/features/access/tunnelStatus.mjs";

const REPO_ROOT = path.resolve(import.meta.dirname, "..");

function readUtf8(relPath) {
  return fs.readFileSync(path.join(REPO_ROOT, relPath), "utf8");
}

test("命名隧道离线时即便保留了 publicUrl 也不得亮绿灯，且应提供启动动作", () => {
  const view = deriveTunnelView({
    publicUrl: "https://nexus.example.com/mcp",
    tunnel: {
      mode: "named",
      state: "down",
      label: "离线",
      publicUrl: "https://nexus.example.com/mcp",
      process: { running: false },
    },
  });

  assert.equal(view.tone, "error");
  assert.equal(view.label, "离线");
  assert.equal(view.running, false);
  assert.equal(view.canToggle, true);
  assert.equal(view.nextAction, "start");
  assert.equal(view.toggleLabel, "启动隧道");
});

test("隧道在线与连接中状态映射及启停动作与托盘口径一致", () => {
  const up = deriveTunnelView({
    publicUrl: "https://nexus.example.com/mcp",
    tunnel: {
      mode: "named",
      state: "up",
      label: "在线",
      process: { running: true },
    },
  });
  assert.equal(up.tone, "success");
  assert.equal(up.running, true);
  assert.equal(up.canToggle, true);
  assert.equal(up.nextAction, "stop");
  assert.equal(up.toggleLabel, "停止隧道");

  const connecting = deriveTunnelView({
    tunnel: {
      mode: "quick",
      state: "connecting",
      label: "连接中",
    },
  });
  assert.equal(connecting.tone, "warning");
  assert.equal(connecting.running, true);
  assert.equal(connecting.canToggle, true);
  assert.equal(connecting.nextAction, "stop");

  const unavailable = deriveTunnelView({
    tunnel: {
      mode: "tailscale",
      state: "unavailable",
      label: "未登录",
    },
  });
  assert.equal(unavailable.tone, "warning");
  assert.equal(unavailable.running, false);
  assert.equal(unavailable.canToggle, true);
  assert.equal(unavailable.nextAction, "start");
});

test("未开启内置隧道（mode=none）即使配置自定义外部入口也保持中性态且禁用启停", () => {
  const customExternal = deriveTunnelView({
    publicUrl: "https://proxy.example.com/mcp",
    tunnel: {
      mode: "none",
      state: "unconfigured",
      label: "外部入口",
    },
  });
  assert.equal(customExternal.tone, "neutral");
  assert.equal(customExternal.label, "外部入口");
  assert.equal(customExternal.canToggle, false);

  const none = deriveTunnelView({
    publicUrl: "",
    tunnel: {
      mode: "none",
      state: "unconfigured",
      label: "未开启",
    },
  });
  assert.equal(none.tone, "neutral");
  assert.equal(none.canToggle, false);
});

test("外部中转隧道模式（mode=external）已配置入口亮绿灯且禁用面板启停，待填入口亮黄灯", () => {
  const ready = deriveTunnelView({
    publicUrl: "https://relay.example.com",
    tunnel: {
      mode: "external",
      state: "up",
      label: "外部中转",
      publicUrl: "https://relay.example.com",
    },
  });
  assert.equal(ready.mode, "external");
  assert.equal(ready.tone, "success");
  assert.equal(ready.label, "外部中转");
  assert.equal(ready.running, true);
  assert.equal(ready.canToggle, false);

  const pending = deriveTunnelView({
    publicUrl: "",
    tunnel: {
      mode: "external",
      state: "unconfigured",
      label: "待填入口",
    },
  });
  assert.equal(pending.mode, "external");
  assert.equal(pending.tone, "warning");
  assert.equal(pending.label, "待填入口");
  assert.equal(pending.running, false);
  assert.equal(pending.canToggle, false);
});

test("命名隧道退避重启态应允许停止，Tailscale 待授权态按未运行处理", () => {
  const restarting = deriveTunnelView({
    tunnel: {
      mode: "named",
      state: "connecting",
      label: "重启中",
      process: { running: false, autoRestarting: true },
    },
  });
  assert.equal(restarting.tone, "warning");
  assert.equal(restarting.running, true);
  assert.equal(restarting.canToggle, true);
  assert.equal(restarting.nextAction, "stop");
  assert.equal(restarting.toggleLabel, "停止隧道");

  const pendingApproval = deriveTunnelView({
    tunnel: {
      mode: "tailscale",
      state: "connecting",
      label: "待授权",
      tailscale: { approvalUrl: "https://login.tailscale.com/f/funnel?node=abc" },
    },
  });
  assert.equal(pendingApproval.tone, "warning");
  assert.equal(pendingApproval.running, false);
  assert.equal(pendingApproval.canToggle, true);
  assert.equal(pendingApproval.nextAction, "start");
  assert.equal(pendingApproval.toggleLabel, "启动隧道");
  assert.equal(
    pendingApproval.tailscaleApprovalUrl,
    "https://login.tailscale.com/f/funnel?node=abc"
  );

  const untrustedApproval = deriveTunnelView({
    tunnel: {
      mode: "tailscale",
      state: "connecting",
      tailscale: { approvalUrl: { invalid: true } },
    },
  });
  assert.equal(untrustedApproval.tailscaleApprovalUrl, "");
  assert.equal(untrustedApproval.running, true);
});

test("异常与边界载荷（null、非字符串 publicUrl、unconfigured、无 label、down+running）均安全降级", () => {
  const empty = deriveTunnelView(null);
  assert.equal(empty.tone, "neutral");
  assert.equal(empty.canToggle, false);

  const nonStringUrl = deriveTunnelView({
    publicUrl: 12345,
    tunnel: { mode: "none", state: "unconfigured", publicUrl: { bad: true }, url: null },
  });
  assert.equal(nonStringUrl.tone, "neutral");
  assert.equal(nonStringUrl.label, "未启用");

  const unconfiguredNamed = deriveTunnelView({
    tunnel: { mode: "named", state: "unconfigured" },
  });
  assert.equal(unconfiguredNamed.tone, "warning");
  assert.equal(unconfiguredNamed.canToggle, false);

  const downButRunning = deriveTunnelView({
    tunnel: { mode: "named", state: "down", process: { running: true } },
  });
  assert.equal(downButRunning.tone, "error");
  assert.equal(downButRunning.label, "离线");
  assert.equal(downButRunning.running, true);
  assert.equal(downButRunning.nextAction, "stop");

  const splitUpButStopped = deriveTunnelView({
    publicUrl: "https://nexus.example.com/mcp",
    tunnel: {
      mode: "named",
      state: "up",
      label: "在线",
      process: { running: false, autoRestarting: false },
    },
  });
  assert.equal(splitUpButStopped.state, "down");
  assert.equal(splitUpButStopped.tone, "error");
  assert.equal(splitUpButStopped.label, "离线");
  assert.equal(splitUpButStopped.shortLabel, "已停止");
  assert.equal(splitUpButStopped.running, false);
  assert.equal(splitUpButStopped.nextAction, "start");
  assert.equal(splitUpButStopped.toggleLabel, "启动隧道");

  const splitConnectingButStopped = deriveTunnelView({
    tunnel: {
      mode: "named",
      state: "connecting",
      label: "连接中",
      process: { running: false },
    },
  });
  assert.equal(splitConnectingButStopped.state, "down");
  assert.equal(splitConnectingButStopped.tone, "error");
  assert.equal(splitConnectingButStopped.label, "离线");
  assert.equal(splitConnectingButStopped.running, false);
  assert.equal(splitConnectingButStopped.toggleLabel, "启动隧道");
});

test("DashboardPage 与 AccessPage 均接入 deriveTunnelView、等待状态刷新完成且避免待授权重复按钮", () => {
  const dashboard = readUtf8("web/src/pages/DashboardPage.tsx");
  const access = readUtf8("web/src/pages/AccessPage.tsx");

  assert.doesNotMatch(
    dashboard,
    /tone\s*=\s*\{\s*publicUrl\s*\?/,
    "DashboardPage 不得再拿 publicUrl 直接决定公网隧道状态灯颜色"
  );
  assert.match(dashboard, /deriveTunnelView\(/);
  assert.match(dashboard, /tone=\{tunnelView\.tone\}/);
  assert.match(dashboard, /await\s+onRefreshStatus\?\.\(\)/);
  assert.match(access, /deriveTunnelView\(/);
  assert.match(access, /tunnelView\.nextAction/);
  assert.match(access, /await\s+onRefresh\(\)/);
  assert.match(access, /tunnelView\.canToggle\s*&&\s*!tailscaleApprovalUrl/);
});
