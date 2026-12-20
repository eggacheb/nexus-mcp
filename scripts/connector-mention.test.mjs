import test from "node:test";
import assert from "node:assert/strict";

import {
  CONNECTOR_MENTION_STORAGE_KEY,
  DEFAULT_CONNECTOR_MENTION,
  loadConnectorMention,
  normalizeConnectorMention,
  saveConnectorMention,
} from "../web/src/lib/connectorMention.mjs";

function createMemoryStorage() {
  const map = new Map();
  return {
    getItem(k) {
      return map.has(k) ? map.get(k) : null;
    },
    setItem(k, v) {
      map.set(k, String(v));
    },
    removeItem(k) {
      map.delete(k);
    },
  };
}

test("默认连接器名与后端 serverInfo.title 对齐为 @Nexus MCP Workspace Hub", () => {
  assert.equal(DEFAULT_CONNECTOR_MENTION, "@Nexus MCP Workspace Hub");
  assert.equal(normalizeConnectorMention(""), "@Nexus MCP Workspace Hub");
  assert.equal(normalizeConnectorMention("   "), "@Nexus MCP Workspace Hub");
  assert.equal(normalizeConnectorMention("@"), "@Nexus MCP Workspace Hub");
});

test("自定义连接器名自动补齐 @ 前缀，清空后回退默认值并清理存储", () => {
  assert.equal(normalizeConnectorMention("My Hub"), "@My Hub");
  assert.equal(normalizeConnectorMention("@My Hub"), "@My Hub");

  const storage = createMemoryStorage();
  assert.equal(loadConnectorMention(storage), DEFAULT_CONNECTOR_MENTION);

  assert.equal(saveConnectorMention(storage, "Team Nexus"), "@Team Nexus");
  assert.equal(storage.getItem(CONNECTOR_MENTION_STORAGE_KEY), "@Team Nexus");
  assert.equal(loadConnectorMention(storage), "@Team Nexus");

  assert.equal(saveConnectorMention(storage, "   "), DEFAULT_CONNECTOR_MENTION);
  assert.equal(storage.getItem(CONNECTOR_MENTION_STORAGE_KEY), null);
  assert.equal(loadConnectorMention(storage), DEFAULT_CONNECTOR_MENTION);
});
