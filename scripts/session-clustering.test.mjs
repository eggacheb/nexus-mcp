import test from "node:test";
import assert from "node:assert/strict";

import {
  hasExplicitWebTitle,
  hasSessionIdentity,
  isEmptyTransportProbe,
  isExplicitSubagentItem,
  pickClusterMetaSources,
} from "../web/src/features/workspace/sessionIdentity.mjs";

test("Channel A 自动标题（webTitleAuto=true）不算显式身份，也不阻止子代理判定", () => {
  const autoMain = {
    sessionId: "s-auto-1",
    webTitle: "查看 parser.rs",
    webTitleAuto: true,
  };
  assert.equal(hasExplicitWebTitle(autoMain), false);
  assert.equal(hasSessionIdentity(autoMain, undefined, false), false);

  const explicitMain = {
    sessionId: "s-exp-1",
    webTitle: "主会话 A",
  };
  assert.equal(hasExplicitWebTitle(explicitMain), true);
  assert.equal(hasSessionIdentity(explicitMain, undefined, false), true);

  const autoSubagent = {
    sessionId: "s-sub-1",
    webTitle: "查看 mod.rs",
    webTitleAuto: true,
    agentRole: "Reviewer",
  };
  assert.equal(isExplicitSubagentItem(autoSubagent), true);

  const blankIdentity = {
    sessionId: "s-blank",
    webUrl: "   ",
    webChatId: "  ",
    webTitle: "   ",
  };
  assert.equal(hasSessionIdentity(blankIdentity, "  ", false), false);
});

test("簇标题与平台选择：显式标题优先于后续自动标题，且不因无链接的新连接错配 webProvider", () => {
  const oldExplicit = {
    sessionId: "s-1",
    webTitle: "Nexus MCP PR1 收敛与部署",
    webProvider: "chatgpt",
  };
  const newAuto = {
    sessionId: "s-2",
    webTitle: "查看 parser.rs",
    webTitleAuto: true,
    webProvider: "claude",
  };
  const { linkSource, titleSource, webProvider } = pickClusterMetaSources([
    oldExplicit,
    newAuto,
  ]);
  assert.equal(linkSource, undefined);
  assert.equal(titleSource?.sessionId, "s-1");
  assert.equal(webProvider, "chatgpt");

  const onlyAutos = [
    { sessionId: "a-1", webTitle: "查看 mod.rs", webTitleAuto: true },
    { sessionId: "a-2", webTitle: "编辑 parser.rs", webTitleAuto: true },
  ];
  const fallback = pickClusterMetaSources(onlyAutos);
  assert.equal(fallback.titleSource?.sessionId, "a-2");
});

test("isEmptyTransportProbe：过滤任意客户端（含 Gemini / mcp）的零调用无身份空握手连接，保留运行中或已有身份/标题/调用的会话", () => {
  for (const clientName of ["mcp", "Gemini", "ChatGPT", "Claude", "", undefined]) {
    assert.equal(
      isEmptyTransportProbe({
        sessionId: `probe-${clientName ?? "none"}`,
        clientName,
        status: "active",
        toolCallCount: 0,
        exactToolCallCount: 0,
        runningCalls: 0,
      }),
      true,
      `clientName=${String(clientName)} 的零调用无身份空探针应被识别过滤`,
    );
  }

  // 一旦发起工具调用（含 runningCalls > 0）、拥有自动/显式标题、targetId、直达链接、置顶、归档或子代理身份，绝不过滤
  const nonProbes = [
    { sessionId: "s-run", clientName: "Gemini", toolCallCount: 0, runningCalls: 1 },
    { sessionId: "s-called", clientName: "Gemini", toolCallCount: 1 },
    { sessionId: "s-exact", clientName: "Gemini", toolCallCount: 0, exactToolCallCount: 1 },
    { sessionId: "s-auto", clientName: "Gemini", toolCallCount: 0, webTitle: "查看 README.md", webTitleAuto: true },
    { sessionId: "s-title", clientName: "Gemini", toolCallCount: 0, webTitle: "排障会话" },
    { sessionId: "s-chat", clientName: "Gemini", toolCallCount: 0, webChatId: "8c42985ceab46fe8" },
    { sessionId: "s-url", clientName: "Gemini", toolCallCount: 0, webUrl: "https://gemini.google.com/app/8c42985ceab46fe8" },
    { sessionId: "s-target", clientName: "Gemini", toolCallCount: 0, targetId: "prj_l7nbzmpk" },
    { sessionId: "s-pin", clientName: "Gemini", toolCallCount: 0, pinned: true },
    { sessionId: "s-arch", clientName: "Gemini", status: "archived", toolCallCount: 0 },
    { sessionId: "s-sub", clientName: "Gemini", toolCallCount: 0, isSubagent: true },
    { sessionId: "s-role", clientName: "Gemini", toolCallCount: 0, agentRole: "Scout" },
  ];
  for (const item of nonProbes) {
    assert.equal(isEmptyTransportProbe(item), false, `${item.sessionId} 不得被误判为空探针`);
  }
});
