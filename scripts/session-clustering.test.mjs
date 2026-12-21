import test from "node:test";
import assert from "node:assert/strict";

import {
  hasExplicitWebTitle,
  hasSessionIdentity,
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
