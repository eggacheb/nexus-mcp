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

test("DashboardPage 与 AccessPage 均接入 deriveTunnelView 且提供隧道启停操作", () => {
  const dashboard = readUtf8("web/src/pages/DashboardPage.tsx");
  const access = readUtf8("web/src/pages/AccessPage.tsx");

  assert.equal(
    /tone=\{publicUrl \? "success" : "neutral"\}/.test(dashboard),
    false,
    "DashboardPage 不得再拿 publicUrl 直接决定公网隧道状态灯颜色"
  );
  assert.match(dashboard, /deriveTunnelView\(/);
  assert.match(dashboard, /\/api\/tunnel/);
  assert.match(access, /deriveTunnelView\(/);
  assert.match(access, /tunnelView\.nextAction/);
});
