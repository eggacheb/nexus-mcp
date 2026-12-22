#!/usr/bin/env node
// 只读核查本机或指定路径的 SQLite WAL history.db（不读取 config.json，自动排除 *_blob 二进制列并脱敏 session_id）。
// 用法：node scripts/inspect-history.mjs [--db <history.db>] [--chat <c_16hex>] [--job <job-N>] [--limit <N>]

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

export function maskSessionId(value) {
  if (value === null || value === undefined || value === "") {
    return value ?? null;
  }
  const s = String(value);
  return s.length > 14 ? `${s.slice(0, 8)}...${s.slice(-4)}` : s;
}

export function resolveDefaultHistoryDbPath() {
  if (process.platform === "win32") {
    const localAppData =
      process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local");
    return path.join(localAppData, "Programs", "nexus-mcp", "history.db");
  }
  if (process.platform === "darwin") {
    return path.join(
      os.homedir(),
      "Library",
      "Application Support",
      "nexus-mcp",
      "history.db",
    );
  }
  const xdgData =
    process.env.XDG_DATA_HOME || path.join(os.homedir(), ".local", "share");
  return path.join(xdgData, "nexus-mcp", "history.db");
}

function sanitizeSessionRow(row, mainRawSid = null) {
  const rawSid = row.session_id ?? null;
  const rawParent = row.parent_session_id ?? null;
  const out = {
    session_id: maskSessionId(rawSid),
    created_at: row.created_at ?? null,
    last_seen: row.last_seen ?? null,
    status: row.status ?? null,
    tool_call_count: row.tool_call_count ?? 0,
    target_id: row.target_id ?? null,
    client_name: row.client_name ?? null,
    web_provider: row.web_provider ?? null,
    web_chat_id: row.web_chat_id ?? null,
    web_title: row.web_title ?? null,
    web_title_auto: row.web_title_auto ?? null,
    agent_role: row.agent_role ?? null,
    is_subagent: row.is_subagent ?? null,
    parent_session_id: maskSessionId(rawParent),
  };
  if (mainRawSid) {
    out.parent_matches_main = rawParent === mainRawSid;
  }
  return out;
}

export function inspectHistoryDb({
  dbPath = resolveDefaultHistoryDbPath(),
  chatId = null,
  jobId = null,
  limit = 15,
} = {}) {
  const resolvedPath = path.resolve(dbPath);
  if (!fs.existsSync(resolvedPath)) {
    throw new Error(`history.db 不存在: ${resolvedPath}`);
  }
  const safeLimit = Math.max(1, Math.min(200, Number(limit) || 15));

  // 使用普通连接配合 PRAGMA query_only = ON，既兼容在线服务持有的 WAL -shm 实时未刷盘帧，又在引擎层阻断任何写操作
  const db = new DatabaseSync(resolvedPath, { open: true });
  try {
    db.exec("PRAGMA query_only = ON;");

    const sessionsWithHash =
      db
        .prepare("SELECT COUNT(*) AS cnt FROM sessions WHERE target_id LIKE '%#%'")
        .get()?.cnt ?? 0;
    const toolCallsWithHash =
      db
        .prepare("SELECT COUNT(*) AS cnt FROM tool_calls WHERE target_id LIKE '%#%'")
        .get()?.cnt ?? 0;

    let chatCluster = null;
    const subRoleBySid = new Map();
    let mainRawSid = null;

    if (chatId && String(chatId).trim()) {
      const cleanHex = String(chatId).trim().replace(/^c_/i, "").toLowerCase();
      const mainRow = db
        .prepare(
          `SELECT session_id, created_at, last_seen, status, tool_call_count, target_id, client_name,
                  web_provider, web_chat_id, web_title, web_title_auto, agent_role, is_subagent, parent_session_id
           FROM sessions
           WHERE LOWER(REPLACE(COALESCE(web_chat_id, ''), 'c_', '')) = ?
           ORDER BY last_seen DESC
           LIMIT 1`,
        )
        .get(cleanHex);

      if (mainRow) {
        mainRawSid = mainRow.session_id;
        const subRows = db
          .prepare(
            `SELECT session_id, created_at, last_seen, status, tool_call_count, target_id, client_name,
                    web_provider, web_chat_id, web_title, web_title_auto, agent_role, is_subagent, parent_session_id
             FROM sessions
             WHERE parent_session_id = ?
             ORDER BY created_at ASC`,
          )
          .all(mainRawSid);

        for (const r of subRows) {
          if (r.session_id && r.agent_role) {
            subRoleBySid.set(r.session_id, r.agent_role);
          }
        }

        chatCluster = {
          mainSession: sanitizeSessionRow(mainRow),
          subagents: subRows.map((r) => sanitizeSessionRow(r, mainRawSid)),
        };
      } else {
        chatCluster = { mainSession: null, subagents: [] };
      }
    }

    const recentSessions = db
      .prepare(
        `SELECT session_id, created_at, last_seen, status, tool_call_count, target_id, client_name,
                web_provider, web_chat_id, web_title, web_title_auto, agent_role, is_subagent, parent_session_id
         FROM sessions
         ORDER BY last_seen DESC
         LIMIT ?`,
      )
      .all(safeLimit)
      .map((r) => sanitizeSessionRow(r, mainRawSid));

    const recentToolCalls = db
      .prepare(
        `SELECT id, seq, session_id, tool, source, upstream_id, target_id, status,
                started_at, ended_at, duration_ms, args_raw_len, args_truncated,
                result_raw_len, result_truncated, is_error
         FROM tool_calls
         ORDER BY seq DESC
         LIMIT ?`,
      )
      .all(safeLimit)
      .map((r) => {
        const rawSid = r.session_id;
        let actor = null;
        if (mainRawSid && rawSid === mainRawSid) {
          actor = "MAIN";
        } else if (subRoleBySid.has(rawSid)) {
          actor = subRoleBySid.get(rawSid);
        }
        return {
          id: r.id,
          seq: r.seq,
          session_id: maskSessionId(rawSid),
          ...(actor ? { actor } : {}),
          tool: r.tool,
          ...(r.source ? { source: r.source } : {}),
          ...(r.upstream_id ? { upstream_id: r.upstream_id } : {}),
          target_id: r.target_id ?? null,
          status: r.status,
          started_at: r.started_at,
          ended_at: r.ended_at ?? null,
          duration_ms: r.duration_ms ?? null,
          args_raw_len: r.args_raw_len ?? 0,
          result_raw_len: r.result_raw_len ?? 0,
          is_error: r.is_error ?? 0,
        };
      });

    const jobStmt = jobId
      ? db.prepare(
          `SELECT job_key, job_id, node_id, status, exit_code, terminated_reason,
                  started_at_ms, updated_at_ms, elapsed_ms, total_bytes, omitted_bytes,
                  target_id, session_id, command_summary, command_raw_len,
                  output_raw_len, output_encoding, length(output_blob) AS output_blob_bytes
           FROM jobs_history
           WHERE job_id = ?
           ORDER BY updated_at_ms DESC
           LIMIT ?`,
        )
      : db.prepare(
          `SELECT job_key, job_id, node_id, status, exit_code, terminated_reason,
                  started_at_ms, updated_at_ms, elapsed_ms, total_bytes, omitted_bytes,
                  target_id, session_id, command_summary, command_raw_len,
                  output_raw_len, output_encoding, length(output_blob) AS output_blob_bytes
           FROM jobs_history
           ORDER BY updated_at_ms DESC
           LIMIT ?`,
        );

    const rawJobs = jobId ? jobStmt.all(jobId, safeLimit) : jobStmt.all(safeLimit);
    const jobsHistory = rawJobs.map((r) => ({
      job_key: r.job_key,
      job_id: r.job_id,
      node_id: r.node_id,
      status: r.status,
      exit_code: r.exit_code ?? null,
      ...(r.terminated_reason ? { terminated_reason: r.terminated_reason } : {}),
      elapsed_ms: r.elapsed_ms ?? null,
      total_bytes: r.total_bytes ?? 0,
      target_id: r.target_id ?? null,
      session_id: maskSessionId(r.session_id),
      command_summary: r.command_summary ?? null,
      output_raw_len: r.output_raw_len ?? 0,
      output_blob_bytes: r.output_blob_bytes ?? 0,
    }));

    return {
      hashResidue: { sessionsWithHash, toolCallsWithHash },
      ...(chatCluster ? { chatCluster } : {}),
      recentSessions,
      recentToolCalls,
      jobsHistory,
    };
  } finally {
    db.close();
  }
}

function parseCliArgs(argv) {
  const opts = {
    dbPath: resolveDefaultHistoryDbPath(),
    chatId: null,
    jobId: null,
    limit: 15,
    help: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") {
      opts.help = true;
    } else if (arg === "--db" && i + 1 < argv.length) {
      opts.dbPath = argv[++i];
    } else if (arg === "--chat" && i + 1 < argv.length) {
      opts.chatId = argv[++i];
    } else if (arg === "--job" && i + 1 < argv.length) {
      opts.jobId = argv[++i];
    } else if (arg === "--limit" && i + 1 < argv.length) {
      opts.limit = Number(argv[++i]);
    } else {
      throw new Error(`未知或缺少值的参数: ${arg}`);
    }
  }
  return opts;
}

const isMain =
  process.argv[1] &&
  import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;

if (isMain) {
  const opts = parseCliArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(
      "用法: node scripts/inspect-history.mjs [--db <history.db>] [--chat <c_16hex>] [--job <job-N>] [--limit <N>]",
    );
    process.exit(0);
  }
  const report = inspectHistoryDb(opts);
  console.log(JSON.stringify(report, null, 2));
}
