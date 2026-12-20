import test from "node:test";
import assert from "node:assert/strict";

import {
  applyLogCursorResponse,
  buildLogsQueryUrl,
  createLogCursorState,
  resetLogCursorForFilter,
} from "../web/src/lib/logCursor.mjs";

test("增量服务日志游标：首次拉取、增量追加与 cursorReset 重置缓冲", () => {
  const s0 = createLogCursorState({ sidsKey: "s1", q: "", level: "" });
  assert.equal(buildLogsQueryUrl(s0, 800), "/api/logs?limit=800&sids=s1");

  const s1 = applyLogCursorResponse(s0, s0.generation, {
    lines: ["l1", "l2"],
    nextSeq: 2,
    cursorReset: false,
  });
  assert.deepEqual(s1.lines, ["l1", "l2"]);
  assert.equal(s1.afterSeq, 2);
  assert.equal(buildLogsQueryUrl(s1, 800), "/api/logs?limit=800&sids=s1&afterSeq=2");

  const s2 = applyLogCursorResponse(s1, s1.generation, {
    lines: ["l3"],
    nextSeq: 3,
    cursorReset: false,
  });
  assert.deepEqual(s2.lines, ["l1", "l2", "l3"]);
  assert.equal(s2.afterSeq, 3);

  // cursorReset=true 时重置本地缓冲并用新游标覆盖
  const s3 = applyLogCursorResponse(s2, s2.generation, {
    lines: ["fresh-1"],
    nextSeq: 10,
    cursorReset: true,
  });
  assert.deepEqual(s3.lines, ["fresh-1"]);
  assert.equal(s3.afterSeq, 10);
});

test("增量服务日志游标：切换 sids/q/level 筛选条件时清零 afterSeq、清空缓冲并丢弃过期在途响应", () => {
  const s0 = createLogCursorState({ sidsKey: "s1", q: "", level: "info" });
  const s1 = applyLogCursorResponse(s0, s0.generation, {
    lines: ["a1", "a2"],
    nextSeq: 5,
    cursorReset: false,
  });
  const staleGen = s1.generation;

  const s2 = resetLogCursorForFilter(s1, { sidsKey: "s2", q: "err", level: "warn" });
  assert.equal(s2.afterSeq, 0);
  assert.deepEqual(s2.lines, []);
  assert.ok(s2.generation > staleGen);
  assert.equal(
    buildLogsQueryUrl(s2, 800),
    "/api/logs?limit=800&sids=s2&q=err&level=warn"
  );

  // 过期在途响应到达必须被丢弃
  const s3 = applyLogCursorResponse(s2, staleGen, {
    lines: ["stale-line"],
    nextSeq: 99,
    cursorReset: false,
  });
  assert.deepEqual(s3.lines, []);
  assert.equal(s3.afterSeq, 0);

  // 当前代际响应正常合入
  const s4 = applyLogCursorResponse(s3, s2.generation, {
    lines: ["new-line"],
    nextSeq: 12,
    cursorReset: false,
  });
  assert.deepEqual(s4.lines, ["new-line"]);
  assert.equal(s4.afterSeq, 12);
});
