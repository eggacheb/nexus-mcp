#!/usr/bin/env node
// 只读核查本机或指定路径的 SQLite WAL history.db（不读取 config.json，自动排除 *_blob 二进制列并脱敏 session_id）。
// 用法：node scripts/inspect-history.mjs [--db <history.db>] [--chat <c_16hex>] [--job <job-N>] [--limit <1..200>]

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

export function resolveDefaultHistoryDbPath({
  env = process.env,
  platform = process.platform,
  cwd = process.cwd(),
  homedir = os.homedir(),
} = {}) {
  const cfgOverride =
    typeof env.NEXUS_MCP_CONFIG === "string" ? env.NEXUS_MCP_CONFIG.trim() : "";
  if (cfgOverride) {
    return path.join(path.dirname(path.resolve(cwd, cfgOverride)), "history.db");
  }

  const cwdDb = path.resolve(cwd, "history.db");
  if (platform === "win32") {
    const localAppData =
      env.LOCALAPPDATA || path.join(homedir, "AppData", "Local");
    const installed = path.join(
      localAppData,
      "Programs",
      "nexus-mcp",
      "history.db",
    );
    return !fs.existsSync(installed) && fs.existsSync(cwdDb)
      ? cwdDb
      : installed;
  }
  if (platform === "darwin") {
    const appBundleDb = path.join(
      homedir,
      "Library",
      "Application Support",
      "nexus-mcp",
      "history.db",
    );
    return !fs.existsSync(appBundleDb) && fs.existsSync(cwdDb)
      ? cwdDb
      : appBundleDb;
  }
  return cwdDb;
}

function validateLimit(rawLimit) {
  if (
    typeof rawLimit !== "number" ||
    !Number.isInteger(rawLimit) ||
    rawLimit < 1 ||
    rawLimit > 200
  ) {
    throw new RangeError(
      `无效的 limit 参数（须为 1..200 的整数）: ${String(rawLimit)}`,
    );
  }
  return rawLimit;
}

function openQueryOnlyDatabase(resolvedPath) {
  try {
    const db = new DatabaseSync(resolvedPath, { open: true });
    db.exec("PRAGMA query_only = ON;");
    return db;
  } catch {
    const db = new DatabaseSync(resolvedPath, { open: true, readOnly: true });
    db.exec("PRAGMA query_only = ON;");
    return db;
  }
}

function sanitizeSessionRow(row, mainSidSet = null) {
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
  if (mainSidSet && mainSidSet.size > 0) {
    out.parent_matches_main = rawParent !== null && mainSidSet.has(rawParent);
  }
  return out;
}

function formatToolCallRow(row, mainSidSet, subRoleBySid) {
  const rawSid = row.session_id;
  let actor = null;
  if (mainSidSet.has(rawSid)) {
    actor = "MAIN";
  } else if (subRoleBySid.has(rawSid)) {
    actor = subRoleBySid.get(rawSid);
  }
  return {
    id: row.id,
    seq: row.seq,
    session_id: maskSessionId(rawSid),
    ...(actor ? { actor } : {}),
    tool: row.tool,
    ...(row.source ? { source: row.source } : {}),
    ...(row.upstream_id ? { upstream_id: row.upstream_id } : {}),
    target_id: row.target_id ?? null,
    status: row.status,
    started_at: row.started_at,
    ended_at: row.ended_at ?? null,
    duration_ms: row.duration_ms ?? null,
    args_raw_len: row.args_raw_len ?? 0,
    result_raw_len: row.result_raw_len ?? 0,
    is_error: row.is_error ?? 0,
  };
}

export function inspectHistoryDb({
  dbPath = resolveDefaultHistoryDbPath(),
  chatId = null,
  jobId = null,
  limit = 15,
} = {}) {
  const safeLimit = validateLimit(limit);
  const resolvedPath = path.resolve(dbPath);
  if (!fs.existsSync(resolvedPath)) {
    throw new Error(
      `history.db 不存在: ${resolvedPath}（请通过 --db <数据目录>/history.db 或环境变量 NEXUS_MCP_CONFIG 指定）`,
    );
  }

  const db = openQueryOnlyDatabase(resolvedPath);
  try {
    const sessionsWithHash =
      db
        .prepare("SELECT COUNT(*) AS cnt FROM sessions WHERE target_id LIKE '%#%'")
        .get()?.cnt ?? 0;
    const toolCallsWithHash =
      db
        .prepare("SELECT COUNT(*) AS cnt FROM tool_calls WHERE target_id LIKE '%#%'")
        .get()?.cnt ?? 0;

    let chatCluster = null;
    const mainSidSet = new Set();
    const subSidSet = new Set();
    const subRoleBySid = new Map();

    if (chatId && String(chatId).trim()) {
      const cleanHex = String(chatId).trim().replace(/^c_/i, "").toLowerCase();
      const mainRows = cleanHex
        ? db
            .prepare(
              `SELECT session_id, created_at, last_seen, status, tool_call_count, target_id, client_name,
                      web_provider, web_chat_id, web_title, web_title_auto, agent_role, is_subagent, parent_session_id
               FROM sessions
               WHERE COALESCE(is_subagent, 0) = 0
                 AND parent_session_id IS NULL
                 AND (
                   CASE
                     WHEN LOWER(TRIM(COALESCE(web_chat_id, ''))) LIKE 'c\\_%' ESCAPE '\\'
                       THEN SUBSTR(LOWER(TRIM(web_chat_id)), 3)
                     ELSE LOWER(TRIM(COALESCE(web_chat_id, '')))
                   END
                 ) = ?
               ORDER BY last_seen DESC`,
            )
            .all(cleanHex)
        : [];

      if (mainRows.length > 0) {
        for (const r of mainRows) {
          if (r.session_id) mainSidSet.add(r.session_id);
        }
        const mainIds = [...mainSidSet];
        const mainPh = mainIds.map(() => "?").join(", ");
        const subRows = db
          .prepare(
            `SELECT session_id, created_at, last_seen, status, tool_call_count, target_id, client_name,
                    web_provider, web_chat_id, web_title, web_title_auto, agent_role, is_subagent, parent_session_id
             FROM sessions
             WHERE parent_session_id IN (${mainPh})
             ORDER BY created_at ASC`,
          )
          .all(...mainIds);

        for (const r of subRows) {
          if (r.session_id) {
            subSidSet.add(r.session_id);
            if (r.agent_role) {
              subRoleBySid.set(r.session_id, r.agent_role);
            }
          }
        }

        const clusterIds = [...mainSidSet, ...subSidSet];
        const clusterPh = clusterIds.map(() => "?").join(", ");
        const clusterToolCalls = db
          .prepare(
            `SELECT id, seq, session_id, tool, source, upstream_id, target_id, status,
                    started_at, ended_at, duration_ms, args_raw_len, args_truncated,
                    result_raw_len, result_truncated, is_error
             FROM tool_calls
             WHERE session_id IN (${clusterPh})
             ORDER BY seq DESC
             LIMIT ?`,
          )
          .all(...clusterIds, safeLimit)
          .map((r) => formatToolCallRow(r, mainSidSet, subRoleBySid));

        const minMainCreated = Math.min(
          ...mainRows.map((r) => Number(r.created_at ?? 0)),
        );
        const namedTargets = [
          ...new Set(
            mainRows
              .map((r) => (typeof r.target_id === "string" ? r.target_id.trim() : ""))
              .filter(Boolean),
          ),
        ];
        const hasDefaultTarget = mainRows.some(
          (r) => !r.target_id || !String(r.target_id).trim(),
        );
        const targetClauses = [];
        const targetArgs = [];
        if (namedTargets.length > 0) {
          targetClauses.push(
            `target_id IN (${namedTargets.map(() => "?").join(", ")})`,
          );
          targetArgs.push(...namedTargets);
        }
        if (hasDefaultTarget) {
          targetClauses.push("(target_id IS NULL OR TRIM(target_id) = '')");
        }
        const unlinkedTargetSessions =
          targetClauses.length > 0
            ? db
                .prepare(
                  `SELECT session_id, created_at, last_seen, status, tool_call_count, target_id, client_name,
                          web_provider, web_chat_id, web_title, web_title_auto, agent_role, is_subagent, parent_session_id
                   FROM sessions
                   WHERE archived_at IS NULL
                     AND session_id NOT IN (${mainPh})
                     AND COALESCE(is_subagent, 0) = 0
                     AND parent_session_id IS NULL
                     AND (agent_role IS NULL OR TRIM(agent_role) = '')
                     AND COALESCE(tool_call_count, 0) > 0
                     AND (web_chat_id IS NULL OR TRIM(web_chat_id) = '')
                     AND last_seen >= ?
                     AND (${targetClauses.join(" OR ")})
                   ORDER BY last_seen DESC
                   LIMIT ?`,
                )
                .all(...mainIds, minMainCreated, ...targetArgs, safeLimit)
                .map((r) => sanitizeSessionRow(r))
            : [];

        chatCluster = {
          mainSession: sanitizeSessionRow(mainRows[0]),
          mainSessions: mainRows.map((r) => sanitizeSessionRow(r)),
          subagents: subRows.map((r) => sanitizeSessionRow(r, mainSidSet)),
          unlinkedTargetSessions,
          clusterToolCalls,
        };
      } else {
        chatCluster = {
          mainSession: null,
          mainSessions: [],
          subagents: [],
          unlinkedTargetSessions: [],
          clusterToolCalls: [],
        };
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
      .map((r) => sanitizeSessionRow(r, mainSidSet));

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
      .map((r) => formatToolCallRow(r, mainSidSet, subRoleBySid));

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
      const raw = argv[++i];
      if (!/^\d+$/.test(raw)) {
        throw new RangeError(`无效的 --limit 参数（须为 1..200 的整数）: ${raw}`);
      }
      opts.limit = validateLimit(Number(raw));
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
      "用法: node scripts/inspect-history.mjs [--db <history.db>] [--chat <c_16hex>] [--job <job-N>] [--limit <1..200>]",
    );
    process.exit(0);
  }
  const report = inspectHistoryDb(opts);
  console.log(JSON.stringify(report, null, 2));
}
