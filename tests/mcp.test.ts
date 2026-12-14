import { expectOk } from "./support/tool.js";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { ExecutorClient } from "../src/executor.js";

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

let client: Client;
let configDir: string;

beforeAll(async () => {
  // 自带隔离配置：不读仓库根的 config.json（那里是部署配置，root 不是 projectRoot）
  configDir = mkdtempSync(path.join(os.tmpdir(), "nexus-mcp-stdio-"));
  const configPath = path.join(configDir, "config.json");
  writeFileSync(
    configPath,
    JSON.stringify({ root: projectRoot, transport: "stdio" }, null, 2),
    "utf8",
  );
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [path.join(projectRoot, "dist", "index.js"), "--stdio"],
    cwd: projectRoot,
    env: { ...process.env, NEXUS_MCP_CONFIG: configPath } as Record<string, string>,
    stderr: "ignore",
  });
  client = new Client({ name: "vitest", version: "0.1.0" });
  await client.connect(transport);
});

afterAll(async () => {
  await client.close();
  rmSync(configDir, { recursive: true, force: true });
});

describe("工具清单", () => {
  it("暴露全部 10 个工具（固定确定性顺序且不导出 outputSchema）", async () => {
    const { tools } = await client.listTools();
    expect(tools.map((t) => t.name)).toEqual([
      "read",
      "write",
      "edit",
      "bash",
      "glob",
      "grep",
      "job_start",
      "job_output",
      "job_kill",
      "target_bind",
    ]);
    for (const tool of tools) {
      expect(tool.outputSchema).toBeUndefined();
    }
  });

  it("initialize 返回非空 instructions，首行 <= 200 字符且含沙箱根、系统与 Shell", () => {
    const instructions = client.getInstructions() ?? "";
    expect(instructions.trim().length).toBeGreaterThan(0);
    const lines = instructions.split("\n");
    const firstLine = lines[0] ?? "";
    expect(firstLine.length).toBeLessThanOrEqual(200);
    expect(firstLine).toContain(projectRoot);
    expect(firstLine).toContain(process.platform === "win32" ? "Windows" : process.platform === "darwin" ? "macOS" : process.platform);
    expect(firstLine).toMatch(/Shell：/);
    expect(lines.length).toBeGreaterThanOrEqual(3);
  });

  it("工具描述核心句不含裸 ASCII 句点且动态带出沙箱根、系统与 Shell，无「工作目录」禁词", async () => {
    const { tools } = await client.listTools();
    for (const tool of tools) {
      const desc = tool.description ?? "";
      expect(desc.trim().length).toBeGreaterThan(0);
      expect(desc).not.toContain("工作目录");
      // 截去后半句动态沙箱根坐标后，核心描述不得含裸 ASCII `.`（防止 Gemini 延迟清单截断）
      const corePart = desc.split("（沙箱根：")[0] ?? desc;
      expect(corePart, `${tool.name} 描述核心句含裸 ASCII 句点: ${corePart}`).not.toContain(".");
    }
    const byName = new Map(tools.map((t) => [t.name, t]));
    for (const name of ["read", "bash", "job_start"]) {
      const desc = byName.get(name)?.description ?? "";
      expect(desc).toContain(`沙箱根：${projectRoot}`);
      expect(desc).toMatch(/Shell：/);
    }
    expect(byName.get("read")?.description).toContain("行号前缀非文件内容");
    expect(byName.get("read")?.description).toContain("包含隐藏与 gitignore 条目");
    expect(byName.get("edit")?.description).toContain("isError: true");
    expect(byName.get("bash")?.description).toContain("45 秒");
  });

  it("全部 10 个工具均具备显式且准确的 ToolAnnotations", async () => {
    const { tools } = await client.listTools();
    const expected: Record<
      string,
      { readOnlyHint: boolean; destructiveHint: boolean; idempotentHint: boolean; openWorldHint: boolean }
    > = {
      read: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
      glob: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
      grep: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
      job_output: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
      write: { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: false },
      edit: { readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false },
      bash: { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true },
      job_start: { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true },
      job_kill: { readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false },
      target_bind: { readOnlyHint: false, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    };
    for (const tool of tools) {
      expect(tool.annotations, `${tool.name} annotations`).toEqual(expected[tool.name]);
    }
  });

  it("Zod 参数校验错误经 createToolError 收口为最多 5 条紧凑字段问题并附修正重试提示（防 SDK 升级回归）", async () => {
    const secretVal = "TOP_SECRET_VAL_XYZ";
    // 1) 未知键回显键名、绝不回显字段值，且附修正重试提示
    const unknownKeyRes = (await client.callTool({
      name: "read",
      arguments: { path: "package.json", extra_unknown_key: secretVal },
    })) as { content: Array<{ type: string; text: string }>; isError?: boolean };
    expect(unknownKeyRes.isError).toBe(true);
    const unknownText = unknownKeyRes.content[0]?.text ?? "";
    expect(unknownText).toContain("extra_unknown_key");
    expect(unknownText).not.toContain(secretVal);
    expect(unknownText).toContain("请修正参数后重试");

    // 2) 超过 5 项参数错误时收敛至最多 5 条并省略其余项
    const badRes = (await client.callTool({
      name: "grep",
      arguments: {
        pattern: 123,
        path: 456,
        glob: 789,
        ignore_case: "yes",
        literal: "no",
        context: 99,
        extra_key_1: secretVal,
      },
    })) as { content: Array<{ type: string; text: string }>; isError?: boolean };
    expect(badRes.isError).toBe(true);
    const errText = badRes.content[0]?.text ?? "";
    expect(errText).toContain("请修正参数后重试");
    expect(errText).toContain("已省略");
    expect(errText).not.toContain(secretVal);
    expect(Buffer.byteLength(errText, "utf8")).toBeLessThanOrEqual(4_096);
    const bulletLines = errText.split("\n").filter((l) => l.startsWith("- "));
    expect(bulletLines.length).toBeLessThanOrEqual(5);
    expect(bulletLines.length).toBeGreaterThanOrEqual(1);
  });

  it("initialize 返回的 serverInfo 携带标准 icons", () => {
    const info = client.getServerVersion();
    expect(info?.name).toBe("nexus-mcp");
    const icons = info?.icons ?? [];
    expect(icons.length).toBeGreaterThanOrEqual(2);
    // src 必须是可公网抓取的 URL，不允许 data URI（Gemini 连接器会拒绝整个连接）
    expect(icons.some((i) => i.mimeType === "image/png" && i.src.endsWith("/icon.png") && !i.src.startsWith("data:"))).toBe(
      true,
    );
    expect(icons.some((i) => i.mimeType === "image/svg+xml" && i.src.endsWith("/favicon.svg") && !i.src.startsWith("data:"))).toBe(
      true,
    );
  });
});

describe("沙箱边界", () => {
  it("拒绝根目录之外的路径", async () => {
    const result = await client.callTool({
      name: "read",
      arguments: { path: "../../etc/passwd" },
    });
    expect(result.isError).toBe(true);
    const text = (result.content as Array<{ type: string; text: string }>)[0]?.text ?? "";
    expect(text).toContain("路径越界");
  });

  it("接受根目录内的相对路径", async () => {
    const result = await client.callTool({
      name: "read",
      arguments: { path: "package.json" },
    });
    expectOk(result);
  });
});

describe("执行层多路并发与按文件写锁", () => {
  it(
    "慢 bash 执行期间并发 read 不被队头阻塞",
    { timeout: 20_000 },
    async () => {
      const slowStarted = Date.now();
      let readFinishedAt = 0;
      let bashFinishedAt = 0;

      const bashPromise = client
        .callTool({
          name: "bash",
          arguments: { command: "sleep 1.5; echo slow-ok" },
        })
        .then((res) => {
          bashFinishedAt = Date.now();
          return res;
        });

      // 略等 150ms 确保 bash 已发出到执行层，再并发发 read
      await new Promise((r) => setTimeout(r, 150));
      const readRes = await client.callTool({
        name: "read",
        arguments: { path: "package.json", offset: 1, limit: 5 },
      });
      readFinishedAt = Date.now();
      expectOk(readRes);

      const bashRes = await bashPromise;
      expectOk(bashRes);
      // read 必须显著早于慢 bash 完成（证明未被串行堵死）
      expect(readFinishedAt - slowStarted).toBeLessThan(1200);
      expect(bashFinishedAt).toBeGreaterThan(readFinishedAt);
    },
  );

  it(
    "同一文件并发 edit 自动串行不丢改动",
    { timeout: 20_000 },
    async () => {
      const rel = `.scratch/.tmp-concurrent-edit-${Date.now()}.txt`;
      const abs = path.join(projectRoot, rel);
      try {
        const lines = Array.from({ length: 6 }, (_, i) => `item-${i}=old`).join("\n") + "\n";
        const w = await client.callTool({ name: "write", arguments: { path: rel, content: lines } });
        expectOk(w);

        const results = await Promise.all(
          Array.from({ length: 6 }, (_, i) =>
            client.callTool({
              name: "edit",
              arguments: {
                path: rel,
                old_string: `item-${i}=old`,
                new_string: `item-${i}=new`,
              },
            }),
          ),
        );
        for (const r of results) expectOk(r);

        const content = readFileSync(abs, "utf8");
        for (let i = 0; i < 6; i += 1) {
          expect(content).toContain(`item-${i}=new`);
        }
      } finally {
        rmSync(abs, { force: true });
      }
    },
  );

  async function withExecutor<T>(
    fn: (exec: ExecutorClient) => Promise<T>,
    extraOptions?: { resolveShell?: () => never },
  ): Promise<T> {
    const exec = new ExecutorClient({
      outputDir: path.join(configDir, "outputs"),
      ...extraOptions,
    });
    try {
      return await fn(exec);
    } finally {
      await exec.close();
    }
  }

  it(
    "单请求超时仅 reject 当前请求，不误杀同执行器内的后台任务",
    { timeout: 20_000 },
    async () => {
      await withExecutor(async (exec) => {
        const started = await exec.jobStart({
          command: "sleep 10",
          root: projectRoot,
          cwd: projectRoot,
          maxOutputBytes: 4096,
          shell: "auto",
        });
        expect(started.job_id).toMatch(/^job-\d+$/);

        // 故意给一个短 IPC deadline，让这条慢 bash 在客户端超时 reject
        await expect(
          exec.bash(
            {
              command: "sleep 1.2",
              root: projectRoot,
              cwd: projectRoot,
              timeoutMs: 5000,
              maxOutputBytes: 4096,
              shell: "auto",
            },
            { deadlineMs: 250 },
          ),
        ).rejects.toThrow("没有响应请求");

        // 执行器仍存活且先前启动的后台任务未被误杀
        const out = await exec.jobOutput({
          jobId: started.job_id,
          offset: 0,
          maxOutputBytes: 4096,
        });
        expect("mode" in out).toBe(false);
        if ("mode" in out) throw new Error("unexpected overview");
        expect(out.status).toBe("running");

        const killed = await exec.jobKill({ jobId: started.job_id });
        expect(killed.killed).toBe(true);
      });
    },
  );

  it("执行层返回 ok: false 时由 ExecutorClient 统一抛出 Error", { timeout: 20_000 }, async () => {
    await withExecutor(async (exec) => {
      await expect(
        exec.jobOutput({
          jobId: "job-999999",
          offset: 0,
          maxOutputBytes: 4096,
        }),
      ).rejects.toThrow(/不存在/);
    });
  });

  it("bash / jobStart 在 Shell 解析失败时返回 rejected Promise 而非同步抛出异常", { timeout: 20_000 }, async () => {
    await withExecutor(
      async (exec) => {
        const bashPromise = exec.bash({
          command: "echo hi",
          root: projectRoot,
          cwd: projectRoot,
          timeoutMs: 1000,
          maxOutputBytes: 4096,
          shell: "git-bash",
        });
        expect(typeof bashPromise.then).toBe("function");
        await expect(bashPromise).rejects.toThrow(/Git Bash|git-bash/i);

        const jobStartPromise = exec.jobStart({
          command: "echo hi",
          root: projectRoot,
          cwd: projectRoot,
          maxOutputBytes: 4096,
          shell: "git-bash",
        });
        expect(typeof jobStartPromise.then).toBe("function");
        await expect(jobStartPromise).rejects.toThrow(/Git Bash|git-bash/i);
      },
      {
        resolveShell: () => {
          throw new Error("找不到 Git Bash（测试注入桩）");
        },
      },
    );
  });
});
