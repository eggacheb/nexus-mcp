import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";

import {
  inspectHistoryDb,
  maskSessionId,
  resolveDefaultHistoryDbPath,
} from "./inspect-history.mjs";

const SCHEMA_SQL = `
  PRAGMA journal_mode = WAL;
  CREATE TABLE sessions (
    session_id TEXT PRIMARY KEY,
    created_at INTEGER,
    last_seen INTEGER,
    status TEXT,
    resumable INTEGER,
    tool_call_count INTEGER,
    target_id TEXT,
    client_name TEXT,
    web_provider TEXT,
    web_chat_id TEXT,
    web_url TEXT,
    web_title TEXT,
    web_title_auto INTEGER,
    agent_role TEXT,
    is_subagent INTEGER,
    parent_session_id TEXT,
    archived_at INTEGER,
    pinned INTEGER
  );
  CREATE TABLE tool_calls (
    id TEXT PRIMARY KEY,
    seq INTEGER,
    session_id TEXT,
    sid TEXT,
    tool TEXT,
    source TEXT,
    upstream_id TEXT,
    target_id TEXT,
    status TEXT,
    started_at INTEGER,
    ended_at INTEGER,
    duration_ms INTEGER,
    args_raw_len INTEGER,
    args_encoding INTEGER,
    args_blob BLOB,
    args_truncated INTEGER,
    result_raw_len INTEGER,
    result_encoding INTEGER,
    result_blob BLOB,
    result_truncated INTEGER,
    is_error INTEGER
  );
  CREATE TABLE jobs_history (
    job_key TEXT PRIMARY KEY,
    job_id TEXT,
    node_id TEXT,
    node_label TEXT,
    pid INTEGER,
    origin TEXT,
    status TEXT,
    exit_code INTEGER,
    terminated_reason TEXT,
    started_at_ms INTEGER,
    updated_at_ms INTEGER,
    elapsed_ms INTEGER,
    total_bytes INTEGER,
    omitted_bytes INTEGER,
    spill_capped INTEGER,
    cwd TEXT,
    scope TEXT,
    target_id TEXT,
    target_label TEXT,
    session_id TEXT,
    command_summary TEXT,
    command_raw_len INTEGER,
    command_encoding INTEGER,
    command_blob BLOB,
    output_raw_len INTEGER,
    output_encoding INTEGER,
    output_blob BLOB
  );
`;

test("maskSessionId 脱敏长会话 ID 并保留短标识原样", () => {
  assert.equal(
    maskSessionId("818cffbd-1234-5678-9abc-def01234256a"),
    "818cffbd...256a",
  );
  assert.equal(maskSessionId("short-id"), "short-id");
  assert.equal(maskSessionId(null), null);
});

test("resolveDefaultHistoryDbPath 与 Rust io.rs 一致：优先 NEXUS_MCP_CONFIG 父目录，Linux 默认取当前目录 history.db", () => {
  const customCfg = path.resolve("/tmp/nexus-custom-dir/config.json");
  assert.equal(
    resolveDefaultHistoryDbPath({
      env: { NEXUS_MCP_CONFIG: `  ${customCfg}  ` },
      platform: "linux",
      cwd: "/var/empty",
      homedir: "/home/demo",
    }),
    path.join(path.dirname(customCfg), "history.db"),
  );

  assert.equal(
    resolveDefaultHistoryDbPath({
      env: {},
      platform: "linux",
      cwd: path.resolve("/srv/nexus-headless"),
      homedir: "/home/demo",
    }),
    path.join(path.resolve("/srv/nexus-headless"), "history.db"),
  );
});

test("inspectHistoryDb 拒绝非法 limit（0、负数、小数、NaN、超上限）", () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "nexus-limit-check-"));
  const dbPath = path.join(tmpDir, "history.db");
  let writer = null;
  try {
    writer = new DatabaseSync(dbPath);
    writer.exec(SCHEMA_SQL);
    for (const badLimit of [0, -5, 3.7, Number.NaN, 201, "abc"]) {
      assert.throws(
        () => inspectHistoryDb({ dbPath, limit: badLimit }),
        /limit/,
        `非法 limit=${String(badLimit)} 必须抛错拒绝`,
      );
    }
  } finally {
    writer?.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("inspectHistoryDb 在 WAL 未刷盘下只读查询：支持大写 C_ 前缀、排除同 chat_id 子代理抢占主会话、聚合多主会话重连簇与 clusterToolCalls", () => {
  const tmpDir = fs.mkdtempSync(
    path.join(os.tmpdir(), "nexus-inspect-history-"),
  );
  const dbPath = path.join(tmpDir, "history.db");
  let writer = null;

  try {
    writer = new DatabaseSync(dbPath);
    writer.exec(SCHEMA_SQL);

    const oldMainSid = "11111111-aaaa-bbbb-cccc-000000001111";
    const mainSid = "818cffbd-aaaa-bbbb-cccc-00000000256a";
    const subASid = "298a26bc-dddd-eeee-ffff-00000000118d";
    const subBSid = "0e154b38-dddd-eeee-ffff-00000000a5e7";
    const splitMainSid = "2bfe62dc-aaaa-bbbb-cccc-000000009ace";
    const noiseSid = "99999999-0000-0000-0000-000000009999";

    // 旧主会话（携带大写 C_ 前缀）及其子代理 A
    writer
      .prepare(
        `INSERT INTO sessions (session_id, created_at, last_seen, status, tool_call_count, target_id, client_name, web_provider, web_chat_id, web_title, agent_role, is_subagent, parent_session_id)
         VALUES (?, 800, 1200, 'dormant', 1, 'prj_demo', 'Gemini', 'gemini', 'C_8c42985ceab46fe8', '验收主会话(旧连接)', NULL, 0, NULL)`,
      )
      .run(oldMainSid);

    writer
      .prepare(
        `INSERT INTO sessions (session_id, created_at, last_seen, status, tool_call_count, target_id, client_name, agent_role, is_subagent, parent_session_id)
         VALUES (?, 900, 1300, 'dormant', 1, 'prj_demo', 'Gemini', 'Smoke-Scout-A', 1, ?)`,
      )
      .run(subASid, oldMainSid);

    // 最新主会话
    writer
      .prepare(
        `INSERT INTO sessions (session_id, created_at, last_seen, status, tool_call_count, target_id, client_name, web_provider, web_chat_id, web_title, agent_role, is_subagent, parent_session_id)
         VALUES (?, 1000, 2000, 'active', 2, 'prj_demo', 'Gemini', 'gemini', '8c42985ceab46fe8', '验收主会话', NULL, NULL, NULL)`,
      )
      .run(mainSid);

    // 子代理 B：刻意携带相同 web_chat_id 且 last_seen=3000 比主会话更新，验证绝不能被误选为 mainSession
    writer
      .prepare(
        `INSERT INTO sessions (session_id, created_at, last_seen, status, tool_call_count, target_id, client_name, web_chat_id, agent_role, is_subagent, parent_session_id)
         VALUES (?, 1500, 3000, 'active', 1, 'prj_demo', 'Gemini', '8c42985ceab46fe8', 'Smoke-Scout-B', 1, ?)`,
      )
      .run(subBSid, mainSid);

    // 同工作目标下因超 30 分钟空闲重连漏调 target_bind 而分裂出的无 web_chat_id 主连接（仅含自动标题）
    writer
      .prepare(
        `INSERT INTO sessions (session_id, created_at, last_seen, status, tool_call_count, target_id, client_name, web_chat_id, web_title, web_title_auto, agent_role, is_subagent, parent_session_id)
         VALUES (?, 2200, 3500, 'active', 5, 'prj_demo', 'Gemini', NULL, '查看 README.md', 1, NULL, NULL, NULL)`,
      )
      .run(splitMainSid);

    writer
      .prepare(
        `INSERT INTO tool_calls (id, seq, session_id, tool, target_id, status, duration_ms, args_raw_len, args_blob, result_raw_len, result_blob, is_error)
         VALUES (?, ?, ?, ?, 'prj_demo', 'ok', 4, 120, ?, 512, ?, 0)`,
      )
      .run(
        "tc-999",
        999,
        mainSid,
        "target_bind",
        Buffer.from([0x78, 0x9c, 0x01]),
        Buffer.from([0x78, 0x9c, 0x02]),
      );

    writer
      .prepare(
        `INSERT INTO tool_calls (id, seq, session_id, tool, target_id, status, duration_ms, args_raw_len, args_blob, result_raw_len, result_blob, is_error)
         VALUES (?, ?, ?, ?, 'prj_demo', 'ok', 6, 147, ?, 1315, ?, 0)`,
      )
      .run(
        "tc-1000",
        1000,
        subASid,
        "read",
        Buffer.from([0x00, 0xff]),
        Buffer.from([0xfe, 0xed]),
      );

    // 穿插 2 条无关会话最新调用，验证 clusterToolCalls 仍能精准捞出本会话簇调用
    for (const seq of [1001, 1002]) {
      writer
        .prepare(
          `INSERT INTO tool_calls (id, seq, session_id, tool, target_id, status, duration_ms, args_raw_len, result_raw_len, is_error)
           VALUES (?, ?, ?, 'glob', 'prj_other', 'ok', 2, 20, 40, 0)`,
        )
        .run(`tc-${seq}`, seq, noiseSid);
    }

    writer
      .prepare(
        `INSERT INTO jobs_history (job_key, job_id, status, exit_code, elapsed_ms, total_bytes, target_id, session_id, command_summary, output_raw_len, output_encoding, output_blob)
         VALUES ('local::job-64::1', 'job-64', 'exited', 0, 3200, 25, 'prj_demo', ?, 'printf ok', 25, 0, ?)`,
      )
      .run(mainSid, Buffer.from("t01-part1\nt01-part2-done\n", "utf8"));

    const report = inspectHistoryDb({
      dbPath,
      chatId: "c_8c42985ceab46fe8",
      jobId: "job-64",
      limit: 2,
    });

    const serialized = JSON.stringify(report);
    for (const raw of [oldMainSid, mainSid, subASid, subBSid, splitMainSid, noiseSid]) {
      assert.ok(!serialized.includes(raw), `不得暴露完整原始 sid: ${raw}`);
    }

    assert.deepEqual(report.hashResidue, {
      sessionsWithHash: 0,
      toolCallsWithHash: 0,
    });
    assert.equal(
      report.chatCluster?.mainSession?.session_id,
      "818cffbd...256a",
      "不得将同 chat_id 的最新子代理误选为主会话",
    );
    assert.equal(report.chatCluster?.mainSessions.length, 2);
    assert.equal(report.chatCluster?.subagents.length, 2);
    assert.deepEqual(
      report.chatCluster?.subagents.map((s) => s.agent_role),
      ["Smoke-Scout-A", "Smoke-Scout-B"],
    );
    assert.ok(
      report.chatCluster?.subagents.every((s) => s.parent_matches_main),
    );
    assert.equal(
      report.chatCluster?.unlinkedTargetSessions?.length,
      1,
      "应检出同工作目标下未关联 web_chat_id 的分裂活跃主连接",
    );
    assert.equal(
      report.chatCluster?.unlinkedTargetSessions?.[0]?.session_id,
      "2bfe62dc...9ace",
    );
    assert.equal(
      inspectHistoryDb({ dbPath, chatId: "c_" }).chatCluster?.mainSession,
      null,
      "空 hex 的 --chat c_ 不得误匹配无 web_chat_id 的会话行",
    );

    // 全局 recentToolCalls (limit=2) 是噪声 tc-1002/1001，但 clusterToolCalls 精准返回本簇的 tc-1000 与 tc-999
    assert.equal(report.recentToolCalls[0].id, "tc-1002");
    assert.equal(report.chatCluster?.clusterToolCalls.length, 2);
    assert.equal(report.chatCluster?.clusterToolCalls[0].id, "tc-1000");
    assert.equal(
      report.chatCluster?.clusterToolCalls[0].actor,
      "Smoke-Scout-A",
    );
    assert.equal(report.chatCluster?.clusterToolCalls[1].id, "tc-999");
    assert.equal(report.chatCluster?.clusterToolCalls[1].actor, "MAIN");

    assert.equal(report.jobsHistory.length, 1);
    assert.equal(report.jobsHistory[0].job_id, "job-64");
    assert.equal(report.jobsHistory[0].output_raw_len, 25);
    assert.equal(report.jobsHistory[0].output_blob_bytes, 25);
  } finally {
    writer?.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("公开文档同步守护：configuration.md 与 README.md 反映无状态 target_id 与 tool-ergonomics-v4 契约", () => {
  const repoRoot = path.resolve(import.meta.dirname, "..");
  const configDoc = fs.readFileSync(
    path.join(repoRoot, "docs", "guides", "configuration.md"),
    "utf8",
  );
  assert.equal(
    /调用文件\/命令工具前先通过\s*`target_bind`\s*绑定/.test(configDoc),
    false,
    "configuration.md 的 requireTargetBinding 不应回退为 ADR-0021 前的强制先 target_bind 表述",
  );

  const readme = fs.readFileSync(path.join(repoRoot, "README.md"), "utf8");
  for (const anchor of [
    "<width>x<height>",
    "tail_only",
    "delete_source",
    "#<角色名>",
  ]) {
    assert.ok(
      readme.includes(anchor),
      `README.md 11 工具表应覆盖关键能力契约标识: ${anchor}`,
    );
  }
});
