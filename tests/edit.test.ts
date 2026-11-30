import { expectOk } from "./support/tool.js";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { projectRoot } from "./support/server.js";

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

async function connectStdio(env: Record<string, string> = {}): Promise<StdioSession> {
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [path.join(projectRoot, "dist", "index.js"), "--stdio"],
    cwd: projectRoot,
    env: { ...process.env, ...env } as Record<string, string>,
    stderr: "ignore",
  });
  const client = new Client({ name: "vitest-edit", version: "0.1.0" });
  await client.connect(transport);
  return {
    client,
    async close() {
      await client.close();
    },
  };
}

async function callEdit(client: Client, args: Record<string, unknown>): Promise<ToolResult> {
  return (await client.callTool({ name: "edit", arguments: args })) as ToolResult;
}

describe("edit 工具", () => {
  let session: StdioSession;
  let root: string;
  let configDir: string;

  beforeAll(async () => {
    root = mkdtempSync(path.join(os.tmpdir(), "nexus-edit-root-"));
    configDir = mkdtempSync(path.join(os.tmpdir(), "nexus-edit-cfg-"));
    const configPath = path.join(configDir, "config.json");
    writeFileSync(
      configPath,
      JSON.stringify({ root, transport: "stdio", shell: "auto" }, null, 2),
      "utf8",
    );
    session = await connectStdio({ NEXUS_MCP_CONFIG: configPath });
  }, 30_000);

  afterAll(async () => {
    await session?.close();
    for (const dir of [root, configDir]) {
      if (dir) rmSync(dir, { recursive: true, force: true });
    }
  });

  const write = (name: string, content: string): void =>
    writeFileSync(path.join(root, name), content, "utf8");
  const readRaw = (name: string): string => readFileSync(path.join(root, name), "utf8");
  const readBytes = (name: string): Buffer => readFileSync(path.join(root, name));

  it(
    "old_string 唯一出现时替换成功，并返回改动位置",
    { timeout: 15_000 },
    async () => {
      write("unique.txt", "alpha\nbeta\ngamma\n");
      const result = await callEdit(session.client, {
        path: "unique.txt",
        old_string: "beta",
        new_string: "BETA",
      });
      expectOk(result);
      const text = textOf(result);
      expect(text.split("\n")[0]).toBe("已编辑 unique.txt（第 2 行，共 3 行）");
      expect(text).toMatch(/1\talpha/);
      expect(text).toMatch(/2\tBETA/);
      expect(text).toMatch(/3\tgamma/);
      expect(readRaw("unique.txt")).toBe("alpha\nBETA\ngamma\n");
    },
  );

  it(
    "单处 edit 增删行后按替换后内容重算行号区间并附前后各 2 行片段（超长行截断至 200 字符）",
    { timeout: 15_000 },
    async () => {
      const longLine = "L" + "汉".repeat(250);
      write("expand.txt", `line1\nline2\nline3\nTARGET\nline5\n${longLine}\nline7\n`);
      const res = await callEdit(session.client, {
        path: "expand.txt",
        old_string: "TARGET",
        new_string: "NEW_A\nNEW_B\nNEW_C",
      });
      expectOk(res);
      const text = textOf(res);
      const lines = text.split("\n");
      // 替换后 NEW_A..NEW_C 位于第 4-6 行，共 9 行；前后各 2 行即第 2-8 行
      expect(lines[0]).toBe("已编辑 expand.txt（第 4-6 行，共 9 行）");
      expect(text).toMatch(/2\tline2/);
      expect(text).toMatch(/4\tNEW_A/);
      expect(text).toMatch(/6\tNEW_C/);
      expect(text).toMatch(/8\tL汉/);
      expect(text).not.toMatch(/1\tline1/);
      expect(text).not.toMatch(/9\tline7/);
      const longSnippetLine = lines.find((l) => l.includes("8\tL汉")) ?? "";
      expect(longSnippetLine.endsWith("...")).toBe(true);
      expect(longSnippetLine.length).toBeLessThan(230);
    },
  );

  it(
    "跨行块替换成功，位置覆盖整个块",
    { timeout: 15_000 },
    async () => {
      write("block.txt", "fn a() {\n    body();\n}\nfn b() {\n}\n");
      const result = await callEdit(session.client, {
        path: "block.txt",
        old_string: "fn a() {\n    body();\n}",
        new_string: "fn a() {\n    body(1);\n}",
      });
      expectOk(result);
      expect(textOf(result)).toContain("第 1-3 行");
      expect(readRaw("block.txt")).toBe("fn a() {\n    body(1);\n}\nfn b() {\n}\n");
    },
  );

  it(
    "多处匹配且未指定 replace_all 时失败并报「匹配到 N 处」且附前 5 处单行预览（单行截断 120 字符），文件不动",
    { timeout: 15_000 },
    async () => {
      const longTail = "Z".repeat(160);
      const body = [
        `row1 x ${longTail}`,
        "row2 x",
        "row3 x",
        "row4 x",
        "row5 x",
        "row6 x",
      ].join("\n") + "\n";
      write("multi.txt", body);
      const result = await callEdit(session.client, {
        path: "multi.txt",
        old_string: "x",
        new_string: "y",
      });
      expect(result.isError).toBe(true);
      const err = textOf(result);
      expect(err).toContain("匹配到 6 处");
      expect(err).toContain("1、2、3、4、5、6");
      expect(err).toContain("1: row1 x");
      expect(err).toContain("5: row5 x");
      expect(err).not.toContain("6: row6 x");
      const previewLine1 = err.split("\n").find((l) => l.includes("1: row1 x")) ?? "";
      expect(previewLine1.endsWith("...")).toBe(true);
      expect(previewLine1.length).toBeLessThan(145);
      expect(readRaw("multi.txt")).toBe(body);
    },
  );

  it(
    "完全不存在时失败，并提示可能是缩进或空白差异（带 missHint 行号）",
    { timeout: 15_000 },
    async () => {
      write("hint.txt", "fn main() {\n    let x = compute(1);\n}\n");
      const result = await callEdit(session.client, {
        path: "hint.txt",
        old_string: "fn main() {\n  let x = compute(1);\n}",
        new_string: "fn main() {\n  let x = compute(2);\n}",
      });
      expect(result.isError).toBe(true);
      const text = textOf(result);
      expect(text).toContain("找不到");
      expect(text).toContain("缩进");
      // missHint 按忽略空白的行投票定位最近区域，行号与 read 一致
      expect(text).toContain("1: fn main() {");
      expect(readRaw("hint.txt")).toBe("fn main() {\n    let x = compute(1);\n}\n");
    },
  );

  it(
    "new_string 已在文件中时提示编辑可能已应用",
    { timeout: 15_000 },
    async () => {
      write("applied.txt", "const value = 42; // 已经改过了\n");
      const result = await callEdit(session.client, {
        path: "applied.txt",
        old_string: "const value = 41; // 已经改过了",
        new_string: "const value = 42; // 已经改过了",
      });
      expect(result.isError).toBe(true);
      expect(textOf(result)).toContain("已经应用");
    },
  );

  it(
    "replace_all 替换全部匹配，并返回替换数量",
    { timeout: 15_000 },
    async () => {
      write("all.txt", "x\nx\nx\n");
      const result = await callEdit(session.client, {
        path: "all.txt",
        old_string: "x",
        new_string: "y",
        replace_all: true,
      });
      expectOk(result);
      expect(textOf(result)).toContain("替换 3 处");
      expect(textOf(result)).toContain("共 3 行");
      // replace_all 多处替换仅返回摘要，不展开代码片段
      expect(textOf(result).split("\n")).toHaveLength(1);
      expect(readRaw("all.txt")).toBe("y\ny\ny\n");
    },
  );

  it(
    "行尾空白有轻微差异时仍能定位（第三级模糊匹配）并在首行标注匹配层级，Tier 2 亦标注",
    { timeout: 15_000 },
    async () => {
      write("fuzzy.txt", "let a = 1;   \nlet b = 2;\t\n");
      const result = await callEdit(session.client, {
        path: "fuzzy.txt",
        old_string: "let a = 1;\nlet b = 2;",
        new_string: "let a = 10;\nlet b = 20;",
      });
      expectOk(result);
      expect(textOf(result).split("\n")[0]).toContain("行尾空白容忍");
      expect(readRaw("fuzzy.txt")).toBe("let a = 10;\nlet b = 20;\n");

      write("unicode-tier2.txt", "const msg = \u201Chello\u201D;\n");
      const t2 = await callEdit(session.client, {
        path: "unicode-tier2.txt",
        old_string: 'const msg = "hello";',
        new_string: 'const msg = "world";',
      });
      expectOk(t2);
      expect(textOf(t2).split("\n")[0]).toContain("Unicode 归一化");
    },
  );

  it(
    "行级模糊匹配要求缩进一致：多行块缩进不同时按找不到处理（与 opencode 一致）",
    { timeout: 15_000 },
    async () => {
      write("indent.txt", "fn a() {\n        body();\n}\n");
      const result = await callEdit(session.client, {
        path: "indent.txt",
        old_string: "fn a() {\n    body();\n}",
        new_string: "fn a() {\n    body(1);\n}",
      });
      expect(result.isError).toBe(true);
      expect(textOf(result)).toContain("找不到");
      expect(readRaw("indent.txt")).toBe("fn a() {\n        body();\n}\n");
    },
  );

  it(
    "CRLF 文件替换后仍是 CRLF，不被改写成 LF",
    { timeout: 15_000 },
    async () => {
      write("crlf.txt", "第一行\r\nsecond\r\nthird\r\n");
      const result = await callEdit(session.client, {
        path: "crlf.txt",
        old_string: "second",
        new_string: "2nd",
      });
      expectOk(result);
      expect(readBytes("crlf.txt")).toEqual(Buffer.from("第一行\r\n2nd\r\nthird\r\n", "utf8"));
    },
  );

  it(
    "混合行尾文件替换后各行保持自己的行尾",
    { timeout: 15_000 },
    async () => {
      write("mixed.txt", "one\r\ntwo\nthree\r\n");
      const first = await callEdit(session.client, {
        path: "mixed.txt",
        old_string: "two",
        new_string: "TWO",
      });
      expectOk(first);
      expect(readBytes("mixed.txt")).toEqual(Buffer.from("one\r\nTWO\nthree\r\n", "utf8"));

      // 跨行替换：保留的行逐字节沿用原行尾，新插入的行继承区域行尾
      const second = await callEdit(session.client, {
        path: "mixed.txt",
        old_string: "one\r\nTWO",
        new_string: "one\r\nTWO\r\n1.5",
      });
      expectOk(second);
      expect(readBytes("mixed.txt")).toEqual(
        Buffer.from("one\r\nTWO\r\n1.5\nthree\r\n", "utf8"),
      );
    },
  );

  it(
    "替换后文件仍是合法 UTF-8，中文不产生乱码",
    { timeout: 15_000 },
    async () => {
      write("utf8.txt", "标题：旧标题\n正文：第一段\n");
      const result = await callEdit(session.client, {
        path: "utf8.txt",
        old_string: "旧标题",
        new_string: "新标题",
      });
      expectOk(result);
      const raw = readBytes("utf8.txt");
      expect(raw.equals(Buffer.from("标题：新标题\n正文：第一段\n", "utf8"))).toBe(true);
      expect(raw.toString("utf8")).not.toContain("\uFFFD");
    },
  );

  it(
    "空 old_string 被拒绝，文件不被清空",
    { timeout: 15_000 },
    async () => {
      write("empty.txt", "keep me\n");
      const result = await callEdit(session.client, {
        path: "empty.txt",
        old_string: "",
        new_string: "x",
      });
      expect(result.isError).toBe(true);
      expect(textOf(result)).toContain("old_string");
      expect(readRaw("empty.txt")).toBe("keep me\n");
    },
  );

  it(
    "文件含空行且 old_string 为纯空白时不会产生零长匹配崩溃或误插入",
    { timeout: 15_000 },
    async () => {
      write("leading-blank.txt", "\nsecond line\n");
      const result = await callEdit(session.client, {
        path: "leading-blank.txt",
        old_string: "   ",
        new_string: "header",
      });
      expect(result.isError).toBe(true);
      expect(textOf(result)).toContain("找不到");
      expect(textOf(result)).not.toContain("意外退出");
      expect(readRaw("leading-blank.txt")).toBe("\nsecond line\n");
    },
  );

  it(
    "edit 目标文件不存在时返回错误并附带 Did you mean 相似路径建议",
    { timeout: 15_000 },
    async () => {
      write("profile.ts", "export const v = 1;\n");
      const res = await callEdit(session.client, {
        path: "proflie.ts",
        old_string: "1",
        new_string: "2",
      });
      expect(res.isError).toBe(true);
      expect(textOf(res)).toContain("Did you mean");
      expect(textOf(res)).toContain("profile.ts");
    },
  );

  it(
    "edit 对带 UTF-8 BOM 文件支持首行替换/多匹配/replace_all/混合行尾并保留单个 BOM，非首行 BOM 不误加头 BOM",
    { timeout: 15_000 },
    async () => {
      // 带 BOM + 混合 CRLF/LF + 多匹配
      writeFileSync(
        path.join(root, "bom-combo.txt"),
        Buffer.concat([
          Buffer.from([0xef, 0xbb, 0xbf]),
          Buffer.from("tag=1\r\ntag=1\nother\r\n", "utf8"),
        ]),
      );
      // 多匹配未开 replace_all 报行号 1、2
      const multi = await callEdit(session.client, {
        path: "bom-combo.txt",
        old_string: "tag=1",
        new_string: "tag=2",
      });
      expect(multi.isError).toBe(true);
      expect(textOf(multi)).toContain("第 1、2 行");

      // replace_all 替换并保留单个 BOM 与各自原始行尾
      const all = await callEdit(session.client, {
        path: "bom-combo.txt",
        old_string: "tag=1",
        new_string: "tag=2",
        replace_all: true,
      });
      expectOk(all);
      expect(readBytes("bom-combo.txt")).toEqual(
        Buffer.concat([
          Buffer.from([0xef, 0xbb, 0xbf]),
          Buffer.from("tag=2\r\ntag=2\nother\r\n", "utf8"),
        ]),
      );

      // 非首行含 \uFEFF 的无 BOM 文件编辑后不误加文件头 BOM
      write("inner-bom.txt", "top\n\uFEFFmid\n");
      const inner = await callEdit(session.client, {
        path: "inner-bom.txt",
        old_string: "top",
        new_string: "TOP",
      });
      expectOk(inner);
      expect(readBytes("inner-bom.txt")).toEqual(Buffer.from("TOP\n\uFEFFmid\n", "utf8"));
    },
  );

  it(
    "edit 拦截含 NUL 字节的二进制文件，且超过 1 MiB 大文件未命中时跳过近似行扫描并提示用 grep",
    { timeout: 15_000 },
    async () => {
      writeFileSync(path.join(root, "nul.bin"), Buffer.from("hello\0world", "utf8"));
      const nulRes = await callEdit(session.client, {
        path: "nul.bin",
        old_string: "hello",
        new_string: "hi",
      });
      expect(nulRes.isError).toBe(true);
      expect(textOf(nulRes)).toMatch(/NUL|二进制/);
      expect(readBytes("nul.bin")).toEqual(Buffer.from("hello\0world", "utf8"));

      const bigContent = "const alpha = 1;\n" + "x".repeat(1_050_000) + "\n";
      write("over-1mb.txt", bigContent);
      const miss = await callEdit(session.client, {
        path: "over-1mb.txt",
        old_string: "const alpha = 2;",
        new_string: "const alpha = 1;",
      });
      expect(miss.isError).toBe(true);
      expect(textOf(miss)).toContain("grep");
      expect(textOf(miss)).not.toContain("最接近的原文");
    },
  );
});
