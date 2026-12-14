import { expectOk } from "./support/tool.js";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { projectRoot } from "./support/server.js";
import { crashHelperBinaryPath } from "../src/executor.js";

interface ToolResult {
  content: Array<{ type: string; text: string }>;
  isError?: boolean;
}

function textOf(result: ToolResult): string {
  return result.content[0]?.text ?? "";
}

interface StdioSession {
  client: Client;
  close(): Promise<void>;
}

/** 起一个 stdio 模式的真实 dist 进程，env 透传给服务进程（用来覆盖执行器路径等） */
async function connectStdio(env: Record<string, string | undefined> = {}): Promise<StdioSession> {
  const merged: Record<string, string> = {};
  for (const [k, v] of Object.entries({ ...process.env, ...env })) {
    if (v !== undefined) merged[k] = v;
  }
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [path.join(projectRoot, "dist", "index.js"), "--stdio"],
    cwd: projectRoot,
    env: merged,
    stderr: "ignore",
  });
  const client = new Client({ name: "vitest-bash", version: "0.1.0" });
  await client.connect(transport);
  return {
    client,
    async close() {
      await client.close();
    },
  };
}

async function callBash(client: Client, args: Record<string, unknown>): Promise<ToolResult> {
  return (await client.callTool({ name: "bash", arguments: args })) as ToolResult;
}

interface TempConfig {
  path: string;
  dir: string;
}

function writeTempConfig(overrides: Record<string, unknown> = {}): TempConfig {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nexus-mcp-cfg-"));
  const configPath = path.join(dir, "config.json");
  writeFileSync(
    configPath,
    JSON.stringify({ root: projectRoot, transport: "stdio", ...overrides }, null, 2),
    "utf8",
  );
  return { path: configPath, dir };
}

/** 起 dist 进程等到它退出，收集 stderr；用于验证启动即报错的配置 */
function serverStderr(configPath: string, env: Record<string, string> = {}): Promise<string> {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [path.join(projectRoot, "dist", "index.js"), "--stdio"], {
      cwd: projectRoot,
      env: { ...process.env, NEXUS_MCP_CONFIG: configPath, ...env } as Record<string, string>,
      stdio: ["ignore", "ignore", "pipe"],
    });
    let collected = "";
    child.stderr?.setEncoding("utf8");
    child.stderr?.on("data", (chunk: string) => {
      collected += chunk;
    });
    child.on("exit", () => resolve(collected));
    child.on("error", reject);
  });
}

describe("bash 工具", () => {
  let session: StdioSession;
  // 自带隔离配置：不读仓库根的 config.json（那里是部署配置，root 不是 projectRoot）
  let mainConfig: TempConfig;

  beforeAll(async () => {
    mainConfig = writeTempConfig();
    session = await connectStdio({
      NEXUS_MCP_CONFIG: mainConfig.path,
      MSYS_NO_PATHCONV: undefined,
    });
  }, 30_000);

  afterAll(async () => {
    await session?.close();
    rmSync(mainConfig.dir, { recursive: true, force: true });
  });

  it(
    "执行命令并返回输出与退出码",
    { timeout: 15_000 },
    async () => {
      const result = await callBash(session.client, { command: "echo hello-nexus" });
      expectOk(result);
      const text = textOf(result);
      expect(text).toContain("exit_code: 0");
      expect(text).toContain("hello-nexus");
    },
  );

  it(
    "在给定工作目录执行命令",
    { timeout: 15_000 },
    async () => {
      const result = await callBash(session.client, { command: "pwd", cwd: "docs" });
      expectOk(result);
      expect(textOf(result)).toContain("docs");
    },
  );

  it(
    "cwd 通过目录链接指向沙箱根外时被拒绝，且盘符大小写差异不误拒合法根内目录",
    { timeout: 20_000 },
    async (t) => {
      const sandboxRoot = mkdtempSync(path.join(os.tmpdir(), "nexus-bash-root-"));
      const outsideDir = mkdtempSync(path.join(os.tmpdir(), "nexus-bash-out-"));
      const subDir = path.join(sandboxRoot, "sub");
      mkdirSync(subDir, { recursive: true });
      const linkPath = path.join(sandboxRoot, "escape-link");
      let linked = false;
      try {
        symlinkSync(outsideDir, linkPath, "junction");
        linked = true;
      } catch {
        // 极端受限环境无法建 junction 时跳过
      }
      const cfg = writeTempConfig({ root: sandboxRoot });
      const isolated = await connectStdio({ NEXUS_MCP_CONFIG: cfg.path });
      try {
        if (!linked) {
          t.skip();
          return;
        }
        const escaped = await callBash(isolated.client, { command: "pwd", cwd: "escape-link" });
        expect(escaped.isError).toBe(true);
        expect(textOf(escaped)).toContain("路径越界");

        if (process.platform === "win32" && /^[A-Za-z]:/.test(subDir)) {
          const flippedDrive =
            (subDir[0] === subDir[0]!.toUpperCase()
              ? subDir[0]!.toLowerCase()
              : subDir[0]!.toUpperCase()) + subDir.slice(1);
          const valid = await callBash(isolated.client, { command: "pwd", cwd: flippedDrive });
          expectOk(valid);
        }

        // 纯空白 cwd 及字面量 "null" / "undefined" 应静默回退到沙箱根
        const blankCwd = await callBash(isolated.client, { command: "echo blank-cwd-ok", cwd: "   " });
        expectOk(blankCwd);
        expect(textOf(blankCwd)).toContain("blank-cwd-ok");

        const nullCwd = await callBash(isolated.client, { command: "echo null-cwd-ok", cwd: "null" });
        expectOk(nullCwd);
        expect(textOf(nullCwd)).toContain("null-cwd-ok");

        const undefCwd = await callBash(isolated.client, { command: "echo undef-cwd-ok", cwd: " UNDEFINED " });
        expectOk(undefCwd);
        expect(textOf(undefCwd)).toContain("undef-cwd-ok");

        // bash 缺失 cwd 给出相对路径、Did you mean 与缺失父目录提示
        const typoCwd = await callBash(isolated.client, { command: "pwd", cwd: "subb" });
        expect(typoCwd.isError).toBe(true);
        expect(textOf(typoCwd)).toContain("Did you mean");
        expect(textOf(typoCwd)).toContain("sub/");
        expect(textOf(typoCwd)).not.toContain(sandboxRoot);

        // 逃逸目录链接下缺失子目录直接报越界，绝不枚举
        const escapeMissing = await callBash(isolated.client, {
          command: "pwd",
          cwd: "escape-link/missing-child",
        });
        expect(escapeMissing.isError).toBe(true);
        expect(textOf(escapeMissing)).toContain("越界");
      } finally {
        await isolated.close();
        rmSync(linkPath, { recursive: true, force: true });
        rmSync(sandboxRoot, { recursive: true, force: true });
        rmSync(outsideDir, { recursive: true, force: true });
        rmSync(cfg.dir, { recursive: true, force: true });
      }
    },
  );

  it(
    "合并标准错误，退出码非零仍正常返回",
    { timeout: 15_000 },
    async () => {
      const result = await callBash(session.client, {
        command: "echo 到标准错误 >&2; printf '到标准输出'; exit 3",
      });
      expectOk(result);
      const text = textOf(result);
      expect(text).toContain("exit_code: 3");
      expect(text).toContain("到标准错误");
      expect(text).toContain("到标准输出");
    },
  );

  it(
    "中文输出不乱码",
    { timeout: 15_000 },
    async () => {
      const result = await callBash(session.client, { command: "echo 你好，世界" });
      expectOk(result);
      expect(textOf(result)).toContain("你好，世界");
    },
  );

  it(
    "Shell 环境变量按约定设置：注入防分页器、防交互 GIT_TERMINAL_PROMPT=0 与终端变量，不注入 CI=1",
    { timeout: 15_000 },
    async () => {
      const result = await callBash(session.client, {
        command:
          'echo "$LANG|$LC_ALL|${MSYS_NO_PATHCONV:-UNSET}|$PAGER|$GIT_PAGER|$GH_PAGER|$TERM|${COLORTERM-UNSET}|$GIT_TERMINAL_PROMPT|${CI:-UNSET}"',
      });
      expectOk(result);
      const text = textOf(result);
      if (process.platform === "win32") {
        expect(text).toContain("zh_CN.UTF-8|C.UTF-8|UNSET|cat|cat|cat|dumb||0|");
      } else {
        expect(text).toContain("|cat|cat|cat|dumb||0|");
        expect(text).not.toContain("|C.UTF-8|");
      }
      expect(text).not.toContain("dumb|UNSET");

      // 空输出命令显式展示（无输出）而非留白
      const emptyRes = await callBash(session.client, { command: "true" });
      expectOk(emptyRes);
      expect(textOf(emptyRes)).toContain("（无输出）");
    },
  );

  it(
    "传入 kill_on_timeout: true 时超时立即终止进程树并返回超时原因",
    { timeout: 15_000 },
    async () => {
      const started = Date.now();
      const result = await callBash(session.client, {
        command: "sleep 5",
        timeout_ms: 1000,
        kill_on_timeout: true,
      });
      const elapsed = Date.now() - started;
      expectOk(result);
      const text = textOf(result);
      expect(text).toContain("timed_out");
      expect(text).toContain("terminated_reason: timeout");
      expect(elapsed).toBeLessThan(8_000);
    },
  );

  it(
    "超时默认自动转入后台任务，返回 promoted_to_job 与 job_id 并可由 job_output / job_kill 接管",
    { timeout: 25_000 },
    async () => {
      const started = Date.now();
      const result = await callBash(session.client, {
        command: "echo before-promote; sleep 20",
        timeout_ms: 1000,
      });
      const elapsed = Date.now() - started;
      expectOk(result);
      expect(elapsed).toBeLessThan(6_000);
      const text = textOf(result);
      expect(text).toContain("promoted_to_job: true");
      expect(text).toContain("status: running");
      const match = text.match(/job_id:\s*(job-\d+)/);
      expect(match).not.toBeNull();
      const jobId = match![1]!;
      // 元数据置顶于输出正文之前，包含精确 next_offset (>0) 与防重复启动提示
      expect(text.indexOf("promoted_to_job: true")).toBeLessThan(text.indexOf("before-promote"));
      expect(text).toContain("before-promote");
      expect(text).toContain("切勿在任务仍在运行时重复启动同一命令");
      expect(text).toContain("wait_for_exit");
      const nextOffMatch = text.match(/offset=(\d+)/);
      expect(nextOffMatch).not.toBeNull();
      const promotedNextOff = Number(nextOffMatch![1]);
      expect(promotedNextOff).toBeGreaterThan(0);

      // 用 job_output(offset=promotedNextOff, wait_ms=0) 续读不重复 before-promote
      const cont = (await session.client.callTool({
        name: "job_output",
        arguments: { job_id: jobId, offset: promotedNextOff, wait_ms: 0 },
      })) as ToolResult;
      expectOk(cont);
      expect(textOf(cont)).toContain("status: running");
      expect(textOf(cont)).not.toContain("before-promote");

      // 用 job_output(offset=0, wait_ms=0) 仍可从头回看已采集输出
      const out = (await session.client.callTool({
        name: "job_output",
        arguments: { job_id: jobId, offset: 0, wait_ms: 0 },
      })) as ToolResult;
      expectOk(out);
      expect(textOf(out)).toContain("status: running");
      expect(textOf(out)).toContain("before-promote");

      // 用 job_kill 终止并确认 terminated_reason: killed
      const kill = (await session.client.callTool({
        name: "job_kill",
        arguments: { job_id: jobId },
      })) as ToolResult;
      expectOk(kill);
      expect(textOf(kill)).toContain("killed: true");
      expect(textOf(kill)).toContain("terminated_reason: killed");

      const after = (await session.client.callTool({
        name: "job_output",
        arguments: { job_id: jobId, wait_ms: 5_000, wait_for_exit: true },
      })) as ToolResult;
      expectOk(after);
      expect(textOf(after)).toContain("status: exited");
      expect(textOf(after)).toContain("terminated_reason: killed");
    },
  );

  it(
    "运行中后台任务达 MAX_RUNNING_JOBS 上限时，超时降级为树杀并明示原因",
    { timeout: 25_000 },
    async () => {
      const cfg = writeTempConfig();
      const isolated = await connectStdio({
        NEXUS_MCP_CONFIG: cfg.path,
        NEXUS_MAX_RUNNING_JOBS: "1",
      });
      try {
        // 无任务时省略 job_id 查概览应返回清晰空提示
        const emptyOverview = (await isolated.client.callTool({
          name: "job_output",
          arguments: {},
        })) as ToolResult;
        expectOk(emptyOverview);
        expect(textOf(emptyOverview)).toContain("当前没有运行中或近期已完成的后台任务");

        const bg = (await isolated.client.callTool({
          name: "job_start",
          arguments: { command: "sleep 15" },
        })) as ToolResult;
        expectOk(bg);

        // job_start 触及并发上限时，报错直接列出运行中 job_id
        const overLimitStart = (await isolated.client.callTool({
          name: "job_start",
          arguments: { command: "sleep 15" },
        })) as ToolResult;
        expect(overLimitStart.isError).toBe(true);
        expect(textOf(overLimitStart)).toContain("并发上限");
        expect(textOf(overLimitStart)).toMatch(/job-\d+/);

        const started = Date.now();
        const res = await callBash(isolated.client, {
          command: "sleep 15",
          timeout_ms: 1000,
        });
        const elapsed = Date.now() - started;
        expectOk(res);
        expect(elapsed).toBeLessThan(6_000);
        const text = textOf(res);
        expect(text).toContain("timed_out");
        expect(text).toContain("terminated_reason: timeout_job_limit");
        // 触及并发上限时直接列出运行中 job_id 便于模型立刻 job_kill
        expect(text).toMatch(/job-\d+/);
      } finally {
        await isolated.close();
        rmSync(cfg.dir, { recursive: true, force: true });
      }
    },
  );

  it(
    "bash 转后台时若预览已截断，next_offset 回退为 0 并明示已截断",
    { timeout: 25_000 },
    async () => {
      const cfg = writeTempConfig({ maxOutputBytes: 512 });
      const isolated = await connectStdio({ NEXUS_MCP_CONFIG: cfg.path });
      try {
        const res = await callBash(isolated.client, {
          command: "seq 1 500; sleep 10",
          timeout_ms: 1000,
        });
        expectOk(res);
        const text = textOf(res);
        expect(text).toContain("promoted_to_job: true");
        expect(text).toContain("当前预览已截断");
        expect(text).toContain("offset=0");
        expect(text).toContain("切勿在任务仍在运行时重复启动同一命令");
        const jobMatch = text.match(/job_id:\s*(job-\d+)/);
        expect(jobMatch).not.toBeNull();
        await isolated.client.callTool({
          name: "job_kill",
          arguments: { job_id: jobMatch![1]! },
        });
      } finally {
        await isolated.close();
        rmSync(cfg.dir, { recursive: true, force: true });
      }
    },
  );

  it(
    "超长输出保留头尾并标注省略的字节数",
    { timeout: 15_000 },
    async () => {
      const result = await callBash(session.client, { command: "seq 1 20000" });
      expectOk(result);
      const text = textOf(result);
      expect(text).toContain("... 已省略 ");
      expect(text).toContain(" 字节 ...");
      expect(text).toContain("共 20000 行");
      expect(text).toContain("1\n2");
      expect(text).toContain("20000");
    },
  );

  it(
    "中文长输出截断后不产生乱码",
    { timeout: 15_000 },
    async () => {
      const result = await callBash(session.client, {
        command: 'for i in $(seq 1 10000); do echo "第${i}行"; done',
      });
      expectOk(result);
      const text = textOf(result);
      expect(text).toContain("... 已省略 ");
      expect(text).not.toContain("\uFFFD");
    },
  );

  it(
    "非 UTF-8 字节出现在超长输出头部时不丢弃后续头部内容",
    { timeout: 15_000 },
    async () => {
      const result = await callBash(session.client, {
        command: "printf 'HEAD_BEFORE\\xff\\xfeHEAD_AFTER\\n'; seq 1 20000",
      });
      expectOk(result);
      const text = textOf(result);
      expect(text).toContain("... 已省略 ");
      expect(text).toContain("HEAD_BEFORE");
      expect(text).toContain("HEAD_AFTER");
    },
  );

  it(
    "孙进程继承管道句柄时，主进程退出后约 1 秒返回不卡死到超时",
    { timeout: 20_000 },
    async () => {
      const started = Date.now();
      const result = await callBash(session.client, {
        command: "sleep 15 & echo parent-done; exit 0",
        timeout_ms: 12_000,
      });
      const elapsed = Date.now() - started;
      expectOk(result);
      const text = textOf(result);
      expect(text).toContain("exit_code: 0");
      expect(text).toContain("parent-done");
      expect(elapsed).toBeLessThan(6_000);
    },
  );

  it(
    "大输出截断返回头尾预览与 job_id，通过 job_output 读回完整中间内容且沙箱根零临时文件",
    { timeout: 25_000 },
    async () => {
      const sandboxRoot = mkdtempSync(path.join(os.tmpdir(), "nexus-spill-root-"));
      const cfg = writeTempConfig({ root: sandboxRoot, maxOutputBytes: 2048 });
      const isolated = await connectStdio({ NEXUS_MCP_CONFIG: cfg.path });
      try {
        const result = await callBash(isolated.client, {
          command: 'for i in $(seq 1 1200); do echo "LINE_${i}_MARKER_0123456789"; done',
        });
        expectOk(result);
        const text = textOf(result);
        expect(text).toContain("exit_code: 0");
        expect(text).toContain("... 已省略 ");
        expect(text).toContain("共 1200 行");
        expect(text).toContain("LINE_1_MARKER_0123456789");
        expect(text).toContain("LINE_1200_MARKER_0123456789");
        expect(text).not.toContain("LINE_600_MARKER_0123456789");

        // 元数据置顶：job_id 与续读引导出现在预览正文之前
        const jobMatch = text.match(/job_id:\s*(job-\d+)/);
        expect(jobMatch).not.toBeNull();
        const jobId = jobMatch![1]!;
        expect(text.indexOf(jobId)).toBeLessThan(text.indexOf("LINE_1_MARKER_0123456789"));
        expect(text).toContain("job_output");

        // 沙箱根内不得产生任何临时文件
        expect(readdirSync(sandboxRoot)).toEqual([]);

        // 通过 job_output 分段读回完整输出，找回中间被截断的 LINE_600
        let offset = 0;
        let full = "";
        for (let page = 0; page < 40; page++) {
          const out = (await isolated.client.callTool({
            name: "job_output",
            arguments: { job_id: jobId, offset },
          })) as ToolResult;
          expectOk(out);
          const pageText = textOf(out);
          expect(pageText).toContain("status: exited");
          const bodyStart = pageText.indexOf("\n\n");
          let body = bodyStart >= 0 ? pageText.slice(bodyStart + 2) : "";
          const hintIdx = body.indexOf("\n\n[下次调用用 offset=");
          if (hintIdx >= 0) body = body.slice(0, hintIdx);
          full += body;
          const nextMatch = pageText.match(/offset=(\d+)/);
          if (!nextMatch) break;
          const nextOffset = Number(nextMatch[1]);
          if (nextOffset <= offset) break;
          offset = nextOffset;
        }
        expect(full).toContain("LINE_1_MARKER_0123456789");
        expect(full).toContain("LINE_600_MARKER_0123456789");
        expect(full).toContain("LINE_1200_MARKER_0123456789");
      } finally {
        await isolated.close();
        rmSync(sandboxRoot, { recursive: true, force: true });
        rmSync(cfg.dir, { recursive: true, force: true });
      }
    },
  );

  it(
    "probeExecutorHandshake 临时探活不传入 NEXUS_OUTPUT_DIR，不触发旧落盘文件清理",
    { timeout: 15_000 },
    async () => {
      const { probeExecutorHandshake } = await import("../src/executor.js");
      const outDir = mkdtempSync(path.join(os.tmpdir(), "nexus-probe-out-"));
      const staleFile = path.join(outDir, "stale.log");
      writeFileSync(staleFile, "old-content", "utf8");
      const oldDate = new Date(Date.now() - 48 * 3600 * 1000);
      utimesSync(staleFile, oldDate, oldDate);

      const prev = process.env.NEXUS_OUTPUT_DIR;
      process.env.NEXUS_OUTPUT_DIR = outDir;
      try {
        const probe = await probeExecutorHandshake();
        expect(probe.ok).toBe(true);
        expect(existsSync(staleFile)).toBe(true);
      } finally {
        if (prev === undefined) delete process.env.NEXUS_OUTPUT_DIR;
        else process.env.NEXUS_OUTPUT_DIR = prev;
        rmSync(outDir, { recursive: true, force: true });
      }
    },
  );
});

describe("执行器意外退出", () => {
  it(
    "协议层返回可读错误而不是挂起",
    { timeout: 20_000 },
    async () => {
      const cfg = writeTempConfig();
      const session = await connectStdio({
        NEXUS_MCP_CONFIG: cfg.path,
        NEXUS_MCP_EXECUTOR: crashHelperBinaryPath(),
      });
      try {
        const result = await callBash(session.client, { command: "echo hi" });
        expect(result.isError).toBe(true);
        const text = textOf(result);
        expect(text).toContain("执行器");
        expect(text).toContain("意外退出");
      } finally {
        await session.close();
        rmSync(cfg.dir, { recursive: true, force: true });
      }
    },
  );
});

describe("shell 配置校验", () => {
  it(
    "显式配置 PowerShell 5.1 时启动即报错并说明原因",
    { timeout: 20_000 },
    async () => {
      const config = writeTempConfig({ shell: "powershell" });
      try {
        const stderr = await serverStderr(config.path);
        expect(stderr).toContain("5.1");
        expect(stderr).toContain(process.platform === "win32" ? "pwsh" : "zsh");
      } finally {
        rmSync(config.dir, { recursive: true, force: true });
      }
    },
  );

  it.runIf(process.platform === "win32")(
    "shell 为 auto 但找不到 Git Bash 时启动即报错",
    { timeout: 20_000 },
    async () => {
      const config = writeTempConfig({ shell: "auto" });
      try {
        const stderr = await serverStderr(config.path, {
          NEXUS_GIT_BASH: "X:\\不存在的路径\\bash.exe",
        });
        expect(stderr).toContain("Git Bash");
        expect(stderr).toContain("pwsh");
      } finally {
        rmSync(config.dir, { recursive: true, force: true });
      }
    },
  );

  it.runIf(process.platform === "win32")(
    "shell 为 pwsh 时命令经 PowerShell 7 执行且中文不乱码、透传非零退出码且支持命名块",
    { timeout: 25_000 },
    async () => {
      const config = writeTempConfig({ shell: "pwsh" });
      const session = await connectStdio({ NEXUS_MCP_CONFIG: config.path });
      try {
        const tools = await session.client.listTools();
        const bashTool = tools.tools.find((t) => t.name === "bash");
        const jobStartTool = tools.tools.find((t) => t.name === "job_start");
        expect(bashTool?.description).toContain("pwsh");
        expect(jobStartTool?.description).toContain("pwsh");

        const result = await callBash(session.client, {
          command: 'Write-Output "pwsh-中文-7"',
        });
        expectOk(result);
        const text = textOf(result);
        expect(text).toContain("exit_code: 0");
        expect(text).toContain("pwsh-中文-7");

        // 原生命令返回非零退出码 2 时不得被 pwsh -Command 折叠为 1
        const exit2 = await callBash(session.client, {
          command: 'cmd /c "exit 2"',
        });
        expectOk(exit2);
        expect(textOf(exit2)).toContain("exit_code: 2");

        // 含 begin/end 顶层命名块的脚本不被拼接破坏
        const namedBlock = await callBash(session.client, {
          command: 'begin { Write-Output "named-begin" } end { Write-Output "named-end" }',
        });
        expectOk(namedBlock);
        expect(textOf(namedBlock)).toContain("exit_code: 0");
        expect(textOf(namedBlock)).toContain("named-begin");
        expect(textOf(namedBlock)).toContain("named-end");

        // pwsh 同样注入防分页器与终端变量
        const envCheck = await callBash(session.client, {
          command: 'Write-Output "$env:PAGER|$env:GIT_PAGER|$env:GH_PAGER|$env:TERM"',
        });
        expectOk(envCheck);
        expect(textOf(envCheck)).toContain("cat|cat|cat|dumb");
      } finally {
        await session.close();
        rmSync(config.dir, { recursive: true, force: true });
      }
    },
  );

  it(
    "动态工具描述含当前 Shell，且缺默认 Shell 时注册工具不阻断非 shell 工具",
    { timeout: 20_000 },
    async () => {
      const { configuredShellLabel } = await import("../src/shell.js");
      const expectedLabel = configuredShellLabel("auto");
      const config = writeTempConfig({ shell: "auto" });
      const session = await connectStdio({ NEXUS_MCP_CONFIG: config.path });
      try {
        const tools = await session.client.listTools();
        const bashTool = tools.tools.find((t) => t.name === "bash");
        const jobStartTool = tools.tools.find((t) => t.name === "job_start");
        expect(bashTool?.description).toContain(expectedLabel);
        expect(jobStartTool?.description).toContain(expectedLabel);
      } finally {
        await session.close();
        rmSync(config.dir, { recursive: true, force: true });
      }

      // 直接验证 registerTools 在找不到 Git Bash 时不抛错，非 shell 工具照常注册
      const { McpServer } = await import("@modelcontextprotocol/sdk/server/mcp.js");
      const { registerTools } = await import("../src/tools.js");
      const prevGitBash = process.env.NEXUS_GIT_BASH;
      process.env.NEXUS_GIT_BASH = "X:\\不存在的路径\\bash.exe";
      try {
        const server = new McpServer({ name: "test-no-git-bash", version: "0.1.0" });
        expect(() =>
          registerTools(server, {
            root: projectRoot,
            transport: "stdio",
            port: 8787,
            panelPort: 8788,
            token: "",
            shell: "auto",
            maxOutputBytes: 64 * 1024,
            defaultTimeoutMs: 120_000,
            logLevel: "info",
            ingressMode: "google",
            commandPolicy: { allow: [], deny: [], onUnmatched: "deny" },
          }),
        ).not.toThrow();
      } finally {
        if (prevGitBash === undefined) delete process.env.NEXUS_GIT_BASH;
        else process.env.NEXUS_GIT_BASH = prevGitBash;
      }
    },
  );

  it("macOS 平台 Shell 解析过滤 fish/nu 并回退 /bin/zsh -> /bin/bash，且工具文案不含 Windows 硬编码", async () => {
    const {
      configuredShellLabel,
      resolveShellForPlatform,
      supportedShellsForPlatform,
      validateShellForPlatform,
    } = await import("../src/shell.js");
    const { missingExecutorMessage } = await import("../src/executor.js");

    expect(supportedShellsForPlatform("darwin")).toEqual(["auto", "zsh", "bash"]);
    expect(supportedShellsForPlatform("win32")).toEqual(["auto", "git-bash", "pwsh"]);

    const hasZshAndBash = (p: string) => p === "/bin/zsh" || p === "/bin/bash";
    const onlyBash = (p: string) => p === "/bin/bash";

    // auto 过滤 fish / nu 回退 /bin/zsh
    expect(
      resolveShellForPlatform("auto", "darwin", { SHELL: "/opt/homebrew/bin/fish" }, hasZshAndBash),
    ).toEqual({ kind: "zsh", program: "/bin/zsh" });
    expect(
      resolveShellForPlatform("auto", "darwin", { SHELL: "/opt/homebrew/bin/nu" }, hasZshAndBash),
    ).toEqual({ kind: "zsh", program: "/bin/zsh" });
    // 无 /bin/zsh 时回退 /bin/bash
    expect(
      resolveShellForPlatform("auto", "darwin", { SHELL: "/opt/homebrew/bin/fish" }, onlyBash),
    ).toEqual({ kind: "bash", program: "/bin/bash" });
    // $SHELL 为 bash 时直接沿用
    expect(
      resolveShellForPlatform("auto", "darwin", { SHELL: "/bin/bash" }, hasZshAndBash),
    ).toEqual({ kind: "bash", program: "/bin/bash" });

    // macOS 校验 auto/zsh/bash 放行且不依赖 git-bash
    expect(() =>
      validateShellForPlatform("auto", "darwin", false, { SHELL: "/bin/zsh" }, hasZshAndBash),
    ).not.toThrow();
    expect(() =>
      validateShellForPlatform("zsh", "darwin", false, {}, hasZshAndBash),
    ).not.toThrow();
    expect(() =>
      validateShellForPlatform("bash", "darwin", false, {}, onlyBash),
    ).not.toThrow();

    // 标签与错误提示不含 git-bash 或 nexus-mcp.exe
    expect(configuredShellLabel("auto", "darwin", { SHELL: "/opt/homebrew/bin/fish" }, hasZshAndBash)).toBe("zsh");
    expect(configuredShellLabel("auto", "darwin", { SHELL: "/bin/bash" }, hasZshAndBash)).toBe("bash");
    const msg = missingExecutorMessage("/Applications/Nexus MCP.app/Contents/MacOS/nexus-executor", "darwin", true);
    expect(msg).not.toContain("nexus-mcp.exe");
    expect(msg).toContain("nexus-mcp");
  });

  it("Windows 平台 Git Bash 自动从非默认盘符 PATH（git.exe / bash.exe）探测并避开 System32 WSL bash", async () => {
    const { gitBashPath, resolveShellForPlatform } = await import("../src/shell.js");

    // 1) 从 PATH 中的 D:\Tools\Git\cmd\git.exe 反推 D:\Tools\Git\bin\bash.exe
    const dDriveGit = (p: string) =>
      p === "D:\\Tools\\Git\\cmd\\git.exe" || p === "D:\\Tools\\Git\\bin\\bash.exe";
    expect(
      resolveShellForPlatform(
        "auto",
        "win32",
        { ProgramFiles: "C:\\Program Files", PATH: "C:\\Windows\\System32;D:\\Tools\\Git\\cmd" },
        dDriveGit,
      ),
    ).toEqual({ kind: "git-bash", program: "D:\\Tools\\Git\\bin\\bash.exe" });

    // 2) 避开 C:\Windows\System32\bash.exe（WSL），命中自定义目录中的 bash.exe
    const customBash = (p: string) =>
      p === "C:\\Windows\\System32\\bash.exe" || p === "E:\\Dev\\Git\\bin\\bash.exe";
    expect(
      gitBashPath(
        { ProgramFiles: "C:\\Program Files", Path: "C:\\Windows\\System32;E:\\Dev\\Git\\bin" },
        customBash,
      ),
    ).toBe("E:\\Dev\\Git\\bin\\bash.exe");

    // 3) 显式 NEXUS_GIT_BASH 始终优先，不回退 PATH
    expect(
      gitBashPath(
        {
          NEXUS_GIT_BASH: "X:\\custom\\bash.exe",
          PATH: "D:\\Tools\\Git\\cmd",
        },
        dDriveGit,
      ),
    ).toContain("bash.exe");
  });
});
