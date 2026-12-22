import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";

import { inspectHistoryDb, maskSessionId } from "./inspect-history.mjs";

test("maskSessionId 脱敏长会话 ID 并保留短标识原样", () => {
  assert.equal(maskSessionId("818cffbd-1234-5678-9abc-def01234256a"), "818cffbd...256a");
  assert.equal(maskSessionId("short-id"), "short-id");
  assert.equal(maskSessionId(null), null);
});

test("inspectHistoryDb 在 WAL 未刷盘下只读查询：按整型 seq 倒序、排除 blob、脱敏 sid 并精确校验主子簇与 jobs_history", () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "nexus-inspect-history-"));
  const dbPath = path.join(tmpDir, "history.db");
  const writer = new DatabaseSync(dbPath);

  try {
    writer.exec(`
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
    `);

    const mainSid = "818cffbd-aaaa-bbbb-cccc-00000000256a";
    const subSid = "298a26bc-dddd-eeee-ffff-00000000118d";

    writer
      .prepare(
        `INSERT INTO sessions (session_id, created_at, last_seen, status, tool_call_count, target_id, client_name, web_provider, web_chat_id, web_title, agent_role, is_subagent, parent_session_id)
         VALUES (?, 1000, 2000, 'active', 2, 'prj_demo', 'Gemini', 'gemini', '8c42985ceab46fe8', '验收主会话', NULL, NULL, NULL)`
      )
      .run(mainSid);

    writer
      .prepare(
        `INSERT INTO sessions (session_id, created_at, last_seen, status, tool_call_count, target_id, client_name, agent_role, is_subagent, parent_session_id)
         VALUES (?, 1500, 2500, 'active', 1, 'prj_demo', 'Gemini', 'Smoke-Scout-A', 1, ?)`
      )
      .run(subSid, mainSid);

    // 刻意构造字典序 "tc-999" > "tc-1000" 的样本，并写入二进制 BLOB 验证 JSON 可序列化
    writer
      .prepare(
        `INSERT INTO tool_calls (id, seq, session_id, tool, target_id, status, duration_ms, args_raw_len, args_blob, result_raw_len, result_blob, is_error)
         VALUES (?, ?, ?, ?, 'prj_demo', 'ok', 4, 120, ?, 512, ?, 0)`
      )
      .run("tc-999", 999, mainSid, "target_bind", Buffer.from([0x78, 0x9c, 0x01]), Buffer.from([0x78, 0x9c, 0x02]));

    writer
      .prepare(
        `INSERT INTO tool_calls (id, seq, session_id, tool, target_id, status, duration_ms, args_raw_len, args_blob, result_raw_len, result_blob, is_error)
         VALUES (?, ?, ?, ?, 'prj_demo', 'ok', 6, 147, ?, 1315, ?, 0)`
      )
      .run("tc-1000", 1000, subSid, "read", Buffer.from([0x00, 0xff]), Buffer.from([0xfe, 0xed]));

    writer
      .prepare(
        `INSERT INTO jobs_history (job_key, job_id, status, exit_code, elapsed_ms, total_bytes, target_id, session_id, command_summary, output_raw_len, output_encoding, output_blob)
         VALUES ('local::job-64::1', 'job-64', 'exited', 0, 3200, 25, 'prj_demo', ?, 'printf ok', 25, 0, ?)`
      )
      .run(mainSid, Buffer.from("t01-part1\nt01-part2-done\n", "utf8"));

    // 保持 writer 未关闭（模拟在线服务持有 WAL），直接只读检查
    const report = inspectHistoryDb({
      dbPath,
      chatId: "c_8c42985ceab46fe8",
      jobId: "job-64",
      limit: 5,
    });

    const serialized = JSON.stringify(report);
    assert.ok(!serialized.includes(mainSid), "不得暴露完整主会话 sid");
    assert.ok(!serialized.includes(subSid), "不得暴露完整子代理 sid");

    assert.deepEqual(report.hashResidue, {
      sessionsWithHash: 0,
      toolCallsWithHash: 0,
    });
    assert.equal(report.chatCluster?.mainSession?.session_id, "818cffbd...256a");
    assert.equal(report.chatCluster?.subagents.length, 1);
    assert.equal(report.chatCluster?.subagents[0].agent_role, "Smoke-Scout-A");
    assert.equal(report.chatCluster?.subagents[0].parent_matches_main, true);

    assert.equal(report.recentToolCalls[0].id, "tc-1000");
    assert.equal(report.recentToolCalls[0].seq, 1000);
    assert.equal(report.recentToolCalls[1].id, "tc-999");

    assert.equal(report.jobsHistory.length, 1);
    assert.equal(report.jobsHistory[0].job_id, "job-64");
    assert.equal(report.jobsHistory[0].output_raw_len, 25);
    assert.equal(report.jobsHistory[0].output_blob_bytes, 25);
  } finally {
    writer.close();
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
  for (const anchor of ["<width>x<height>", "tail_only", "delete_source", "#<角色名>"]) {
    assert.ok(
      readme.includes(anchor),
      `README.md 11 工具表应覆盖关键能力契约标识: ${anchor}`,
    );
  }
});
