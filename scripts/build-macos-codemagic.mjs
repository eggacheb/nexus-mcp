#!/usr/bin/env node
/**
 * 通过 Codemagic REST API v3 手动触发 macOS (darwin-arm64) 构建、轮询状态、
 * 失败时拉取失败步骤日志、成功后下载构建产物到本地目录（默认 release/）。
 *
 * 所需环境变量（支持自动回退读取 Windows User 级环境变量）：
 *   CODEMAGIC_API_TOKEN  Codemagic 个人 API Token
 *   CODEMAGIC_APP_ID     Codemagic Application ID（也可用 --app-id 传入）
 *
 * 用法示例：
 *   node scripts/build-macos-codemagic.mjs
 *   node scripts/build-macos-codemagic.mjs --branch main --out release
 *   node scripts/build-macos-codemagic.mjs --tag v0.7.0
 *   node scripts/build-macos-codemagic.mjs --build-id <已有 build_id 仅追踪与下载>
 */

import { execFileSync, execSync } from "node:child_process";
import { createWriteStream, mkdirSync, unlinkSync } from "node:fs";
import { basename, resolve } from "node:path";
import { Readable } from "node:stream";
import { finished } from "node:stream/promises";

process.env.NODE_USE_ENV_PROXY = process.env.NODE_USE_ENV_PROXY ?? "1";

const API_BASE = "https://codemagic.io";
const TERMINAL_STATUSES = new Set([
  "finished",
  "failed",
  "canceled",
  "cancelled",
  "timeout",
  "skipped",
]);

function parseArgs(argv) {
  const opts = {
    appId: "",
    workflowId: "macos-arm64",
    branch: "",
    tag: "",
    buildId: "",
    outDir: "release",
    pollIntervalSec: 15,
    timeoutMin: 35,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`参数 ${arg} 缺少取值`);
      return argv[++i];
    };
    if (arg === "--app-id") opts.appId = next();
    else if (arg === "--workflow") opts.workflowId = next();
    else if (arg === "--branch") opts.branch = next();
    else if (arg === "--tag") opts.tag = next();
    else if (arg === "--build-id") opts.buildId = next();
    else if (arg === "--out") opts.outDir = next();
    else if (arg === "--poll-sec") opts.pollIntervalSec = Number(next());
    else if (arg === "--timeout-min") opts.timeoutMin = Number(next());
    else if (arg === "-h" || arg === "--help") {
      console.log(
        "用法: node scripts/build-macos-codemagic.mjs [--branch main | --tag vX.Y.Z] [--workflow macos-arm64] [--app-id <id>] [--out release] [--build-id <id>]",
      );
      process.exit(0);
    } else {
      throw new Error(`未知参数: ${arg}`);
    }
  }
  if (!opts.buildId && !opts.branch && !opts.tag) {
    opts.branch = "main";
  }
  if (opts.branch && opts.tag) {
    throw new Error("--branch 与 --tag 只能二选一");
  }
  return opts;
}

function readEnvWithWindowsFallback(name) {
  const direct = process.env[name]?.trim();
  if (direct) return direct;
  if (process.platform === "win32") {
    try {
      const val = execSync(
        `powershell -NoProfile -Command "[Environment]::GetEnvironmentVariable('${name}','User')"`,
        { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] },
      ).trim();
      if (val) return val;
    } catch {
      // 忽略回退失败
    }
  }
  return "";
}

function authHeadersForUrl(url, token) {
  try {
    return new URL(url).origin === API_BASE ? { "x-auth-token": token } : {};
  } catch {
    return {};
  }
}

async function apiJson(path, token, init = {}) {
  const url = path.startsWith("http") ? path : `${API_BASE}${path}`;
  const res = await fetch(url, {
    ...init,
    headers: {
      "Content-Type": "application/json",
      ...authHeadersForUrl(url, token),
      ...(init.headers || {}),
    },
  });
  const text = await res.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    // 非 JSON 响应按原文本报错
  }
  if (!res.ok) {
    throw new Error(`Codemagic API ${init.method || "GET"} ${path} 失败 (${res.status}): ${text.slice(0, 600)}`);
  }
  return json;
}

async function startBuild(appId, opts, token) {
  const payload = {
    workflow_id: opts.workflowId,
    ...(opts.tag ? { tag: opts.tag } : { branch: opts.branch }),
  };
  const data = await apiJson(`/api/v3/apps/${encodeURIComponent(appId)}/builds`, token, {
    method: "POST",
    body: JSON.stringify(payload),
  });
  const buildId =
    data?.data?.id ||
    data?.data?.build_id ||
    data?.build_id ||
    data?.buildId ||
    data?.id ||
    data?._id ||
    data?.build?.id ||
    data?.build?._id;
  if (!buildId) {
    throw new Error(`触发构建成功但未解析到 build_id，原始响应: ${JSON.stringify(data)}`);
  }
  return buildId;
}

function extractBuildObj(data) {
  return data?.data || data?.build || data || {};
}

function extractActions(res) {
  if (Array.isArray(res)) return res;
  if (Array.isArray(res?.data)) return res.data;
  return res?.actions || res?.buildActions || [];
}

async function fetchCurrentActionSummary(buildId, token) {
  try {
    const res = await apiJson(`/api/v3/builds/${encodeURIComponent(buildId)}/actions`, token);
    const actions = extractActions(res);
    const running = actions.find((a) =>
      ["running", "in_progress", "building"].includes(String(a.status || "").toLowerCase()),
    );
    if (running) {
      return `${running.name || running.type} (${running.status})`;
    }
    const doneCount = actions.filter((a) =>
      ["finished", "success", "skipped"].includes(String(a.status || "").toLowerCase()),
    ).length;
    if (actions.length > 0 && doneCount > 0) {
      return `已完成 ${doneCount}/${actions.length} 步`;
    }
  } catch {
    // 进度查询失败不影响主轮询
  }
  return "";
}

async function printFailedActions(buildId, token) {
  try {
    const res = await apiJson(`/api/v3/builds/${encodeURIComponent(buildId)}/actions`, token);
    const actions = extractActions(res);
    const failed = actions.filter(
      (a) => a.status && !["finished", "success", "skipped"].includes(String(a.status).toLowerCase()),
    );
    if (failed.length === 0) return;
    console.error("\n--- 失败步骤摘要 ---");
    for (const act of failed) {
      console.error(`步骤: ${act.name || act.type} | status=${act.status}`);
      const actionId = act.id || act._id;
      const logUrl =
        act.log_url ||
        act.logUrl ||
        (actionId
          ? `${API_BASE}/api/v3/builds/${encodeURIComponent(buildId)}/actions/${encodeURIComponent(actionId)}/log`
          : "");
      if (logUrl) {
        try {
          const logRes = await fetch(logUrl, { headers: authHeadersForUrl(logUrl, token) });
          if (logRes.ok) {
            const logText = await logRes.text();
            const lines = logText.trimEnd().split(/\r?\n/);
            const tail = lines.slice(-60).join("\n");
            console.error(tail);
          } else {
            console.error(`(拉取步骤日志失败 HTTP ${logRes.status})`);
          }
        } catch (err) {
          console.error(`(拉取步骤日志异常: ${err.message})`);
        }
      }
    }
  } catch (err) {
    console.error(`获取失败步骤详情失败: ${err.message}`);
  }
}

function unpackBundleZip(zipPath, absOut) {
  if (process.platform === "win32") {
    const script = [
      "Add-Type -AssemblyName System.IO.Compression.FileSystem",
      `$z = [System.IO.Compression.ZipFile]::OpenRead('${zipPath.replace(/'/g, "''")}')`,
      "$out = @()",
      "foreach ($e in $z.Entries) {",
      "  if ([string]::IsNullOrEmpty($e.Name)) { continue }",
      `  $dest = Join-Path '${absOut.replace(/'/g, "''")}' $e.Name`,
      "  [System.IO.Compression.ZipFileExtensions]::ExtractToFile($e, $dest, $true)",
      "  $out += $dest",
      "}",
      "$z.Dispose()",
      "$out -join \"`n\"",
    ].join("; ");
    const out = execFileSync("powershell", ["-NoProfile", "-Command", script], { encoding: "utf8" }).trim();
    return out ? out.split(/\r?\n/).filter(Boolean) : [];
  }
  execFileSync("unzip", ["-oj", zipPath, "-d", absOut], { stdio: "ignore" });
  const list = execFileSync("unzip", ["-Z1", zipPath], { encoding: "utf8" })
    .split(/\r?\n/)
    .filter((l) => l && !l.endsWith("/"))
    .map((l) => resolve(absOut, basename(l)));
  return list;
}

async function downloadArtifacts(build, outDir, token) {
  const list = build.artefacts || build.artifacts || [];
  if (!Array.isArray(list) || list.length === 0) {
    console.warn("构建成功，但未返回任何可下载产物。");
    return [];
  }
  const absOut = resolve(outDir);
  mkdirSync(absOut, { recursive: true });
  const saved = [];
  for (const item of list) {
    const url = item.short_lived_download_url || item.url || item.download_url;
    const rawName = item.name || (url ? basename(new URL(url).pathname) : "");
    if (!url || !rawName) continue;
    const dest = resolve(absOut, basename(rawName));
    console.log(`下载产物: ${basename(rawName)} -> ${dest}`);
    const res = await fetch(url, { headers: authHeadersForUrl(url, token) });
    if (!res.ok || !res.body) {
      throw new Error(`下载产物 ${rawName} 失败 (HTTP ${res.status})`);
    }
    const ws = createWriteStream(dest);
    await finished(Readable.fromWeb(res.body).pipe(ws));
    if (item.type === "bundle" && dest.toLowerCase().endsWith(".zip")) {
      const extracted = unpackBundleZip(dest, absOut);
      unlinkSync(dest);
      saved.push(...extracted);
    } else {
      saved.push(dest);
    }
  }
  return saved;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const token = readEnvWithWindowsFallback("CODEMAGIC_API_TOKEN");
  if (!token) {
    throw new Error("未找到环境变量 CODEMAGIC_API_TOKEN，请先配置 Codemagic API Token。");
  }
  const appId = opts.appId || readEnvWithWindowsFallback("CODEMAGIC_APP_ID");
  if (!opts.buildId && !appId) {
    throw new Error("未提供 --app-id 且未找到环境变量 CODEMAGIC_APP_ID。");
  }

  let buildId = opts.buildId;
  if (!buildId) {
    console.log(
      `触发 Codemagic 构建: workflow=${opts.workflowId} ${opts.tag ? `tag=${opts.tag}` : `branch=${opts.branch}`}`,
    );
    buildId = await startBuild(appId, opts, token);
    console.log(`已启动 build_id=${buildId}`);
    console.log(`页面地址: https://codemagic.io/app/${appId}/build/${buildId}`);
  } else {
    console.log(`追踪已有构建 build_id=${buildId}`);
  }

  const startedAt = Date.now();
  const deadline = startedAt + opts.timeoutMin * 60_000;
  let lastStatus = "";
  let lastAction = "";
  let lastHeartbeatAt = startedAt;
  let finalBuild = null;

  while (Date.now() < deadline) {
    const data = await apiJson(`/api/v3/builds/${encodeURIComponent(buildId)}`, token);
    const build = extractBuildObj(data);
    const status = String(build.status || "unknown").toLowerCase();
    const now = Date.now();
    if (status !== lastStatus) {
      console.log(`[${new Date(now).toISOString()}] status=${status}`);
      lastStatus = status;
      lastHeartbeatAt = now;
    }
    if (TERMINAL_STATUSES.has(status)) {
      finalBuild = build;
      break;
    }
    if (!["queued", "waiting"].includes(status)) {
      const actionSummary = await fetchCurrentActionSummary(buildId, token);
      if (actionSummary && actionSummary !== lastAction) {
        console.log(`[${new Date(now).toISOString()}] action=${actionSummary}`);
        lastAction = actionSummary;
        lastHeartbeatAt = now;
      }
    } else if (now - lastHeartbeatAt >= 60_000) {
      const elapsedSec = Math.floor((now - startedAt) / 1000);
      const mins = Math.floor(elapsedSec / 60);
      const secs = elapsedSec % 60;
      console.log(`[${new Date(now).toISOString()}] status=${status} (已等待 ${mins}m${secs}s)`);
      lastHeartbeatAt = now;
    }
    await new Promise((r) => setTimeout(r, opts.pollIntervalSec * 1000));
  }

  if (!finalBuild) {
    throw new Error(`等待构建超时（>${opts.timeoutMin} 分钟），build_id=${buildId}`);
  }

  const finalStatus = String(finalBuild.status || "").toLowerCase();
  if (finalStatus !== "finished") {
    console.error(`构建未成功结束: status=${finalStatus}`);
    if (finalBuild.failure_message) {
      console.error(`失败原因: ${finalBuild.failure_message}`);
    }
    await printFailedActions(buildId, token);
    process.exit(1);
  }

  const files = await downloadArtifacts(finalBuild, opts.outDir, token);
  console.log(`\n构建成功！共下载 ${files.length} 个产物：`);
  for (const f of files) console.log(`  - ${f}`);
}

main().catch((err) => {
  console.error(`错误: ${err.message}`);
  process.exit(1);
});
