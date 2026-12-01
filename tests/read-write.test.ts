import { expectOk } from "./support/tool.js";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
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
  const client = new Client({ name: "vitest-rw", version: "0.1.0" });
  await client.connect(transport);
  return {
    client,
    async close() {
      await client.close();
    },
  };
}

async function callRead(client: Client, args: Record<string, unknown>): Promise<ToolResult> {
  return (await client.callTool({ name: "read", arguments: args })) as ToolResult;
}

async function callWrite(client: Client, args: Record<string, unknown>): Promise<ToolResult> {
  return (await client.callTool({ name: "write", arguments: args })) as ToolResult;
}

function makeFileSymlink(target: string, link: string): boolean {
  try {
    symlinkSync(target, link, "file");
    return true;
  } catch {
    return false;
  }
}

/**
 * 造一个「根内入口 → 根外目标」的逃逸链接。
 * 文件符号链接需要特权（EPERM 时退回目录 junction——免特权，且同样被
 * canonicalize 解析成根外真实路径），都造不出来返回 null。
 */
function makeEscapeLink(root: string, outside: string):
  | { readPath: string; writePath: string }
  | null {
  const fileLink = path.join(root, "leak.md");
  if (makeFileSymlink(path.join(outside, "target.txt"), fileLink)) {
    return { readPath: "leak.md", writePath: "leak.md" };
  }
  try {
    symlinkSync(outside, path.join(root, "leakdir"), "junction");
    return { readPath: "leakdir/target.txt", writePath: "leakdir/new.txt" };
  } catch {
    return null;
  }
}

describe("read/write 工具", () => {
  let session: StdioSession;
  let root: string;
  let outside: string;
  const configDirs: string[] = [];

  beforeAll(async () => {
    root = mkdtempSync(path.join(os.tmpdir(), "nexus-rw-root-"));
    outside = mkdtempSync(path.join(os.tmpdir(), "nexus-rw-out-"));
    const configDir = mkdtempSync(path.join(os.tmpdir(), "nexus-rw-cfg-"));
    const configPath = path.join(configDir, "config.json");
    writeFileSync(
      configPath,
      JSON.stringify({ root, transport: "stdio", shell: "auto" }, null, 2),
      "utf8",
    );
    session = await connectStdio({ NEXUS_MCP_CONFIG: configPath });
    // config 目录在 afterAll 一并清理
    configDirs.push(configDir);
  }, 30_000);

  afterAll(async () => {
    await session?.close();
    for (const dir of [root, outside, ...configDirs]) {
      if (dir) rmSync(dir, { recursive: true, force: true });
    }
  });

  it(
    "read 返回带行号的内容，行号与文件真实行号一致",
    { timeout: 15_000 },
    async () => {
      const file = path.join(root, "numbered.txt");
      writeFileSync(file, "alpha\nbeta\ngamma\n", "utf8");
      const result = await callRead(session.client, { path: "numbered.txt" });
      expectOk(result);
      const text = textOf(result);
      expect(text).toMatch(/1\talpha/);
      expect(text).toMatch(/2\tbeta/);
      expect(text).toMatch(/3\tgamma/);
    },
  );

  it(
    "offset 与 limit 按行切分，行号保持真实编号",
    { timeout: 15_000 },
    async () => {
      const file = path.join(root, "sliced.txt");
      const lines = Array.from({ length: 10 }, (_, i) => `第${i + 1}行`);
      writeFileSync(file, lines.join("\n") + "\n", "utf8");
      const result = await callRead(session.client, { path: "sliced.txt", offset: 4, limit: 3 });
      expectOk(result);
      const text = textOf(result);
      expect(text).toMatch(/4\t第4行/);
      expect(text).toMatch(/6\t第6行/);
      expect(text).not.toContain("第3行");
      expect(text).not.toContain("第7行");
    },
  );

  it(
    "read 支持负 offset 尾读，保留真实行号并钳制超大负偏移，拒绝 offset=0",
    { timeout: 15_000 },
    async () => {
      const file = path.join(root, "tail-neg.txt");
      const lines = Array.from({ length: 10 }, (_, i) => `row-${i + 1}`);
      writeFileSync(file, lines.join("\n") + "\n", "utf8");

      const last3 = await callRead(session.client, { path: "tail-neg.txt", offset: -3 });
      expectOk(last3);
      expect(textOf(last3)).toMatch(/8\trow-8/);
      expect(textOf(last3)).toMatch(/10\trow-10/);
      expect(textOf(last3)).not.toContain("row-7");

      const clamp = await callRead(session.client, { path: "tail-neg.txt", offset: -50, limit: 2 });
      expectOk(clamp);
      expect(textOf(clamp)).toMatch(/1\trow-1/);
      expect(textOf(clamp)).toMatch(/2\trow-2/);
      expect(textOf(clamp)).toContain("offset=3");

      const zero = await callRead(session.client, { path: "tail-neg.txt", offset: 0 });
      expect(zero.isError).toBe(true);
    },
  );

  it(
    "offset 超出文件末尾时自动回退读取末尾最多 100 行并在头部标注，空文件提示空文件",
    { timeout: 15_000 },
    async () => {
      const file = path.join(root, "tail.txt");
      writeFileSync(file, "一\n二\n三\n", "utf8");
      const partial = await callRead(session.client, { path: "tail.txt", offset: 2, limit: 50 });
      expectOk(partial);
      const text = textOf(partial);
      expect(text.split("\n")[0]).toMatch(/^\[文件 tail\.txt \| 第 2-3 行，共 3 行\]$/);
      expect(text).toMatch(/2\t二/);
      expect(text).toMatch(/3\t三/);
      expect(text).not.toMatch(/1\t一/);

      const beyond = await callRead(session.client, { path: "tail.txt", offset: 99 });
      expectOk(beyond);
      const beyondText = textOf(beyond);
      expect(beyondText.split("\n")[0]).toContain("共 3 行");
      expect(beyondText.split("\n")[0]).toContain("99");
      expect(beyondText).toMatch(/1\t一/);
      expect(beyondText).toMatch(/3\t三/);

      const bigTail = path.join(root, "big-tail.txt");
      writeFileSync(
        bigTail,
        Array.from({ length: 150 }, (_, i) => `r-${i + 1}`).join("\n") + "\n",
        "utf8",
      );
      const fallback100 = await callRead(session.client, { path: "big-tail.txt", offset: 999 });
      expectOk(fallback100);
      const fbText = textOf(fallback100);
      expect(fbText.split("\n")[0]).toContain("第 51-150 行，共 150 行");
      expect(fbText.split("\n")[0]).toContain("999");
      expect(fbText).toMatch(/51\tr-51/);
      expect(fbText).toMatch(/150\tr-150/);
      expect(fbText).not.toContain("r-50\n");

      writeFileSync(path.join(root, "empty.txt"), "", "utf8");
      const empty = await callRead(session.client, { path: "empty.txt" });
      expectOk(empty);
      expect(textOf(empty)).toContain("空文件");

      const emptyBeyond = await callRead(session.client, { path: "empty.txt", offset: 5 });
      expectOk(emptyBeyond);
      expect(textOf(emptyBeyond)).toContain("空文件");
      expect(textOf(emptyBeyond)).toContain("5");
    },
  );

  it(
    "单次读取行数有上限，超限时在头部提示用 offset 继续",
    { timeout: 15_000 },
    async () => {
      const file = path.join(root, "big.txt");
      const lines = Array.from({ length: 2100 }, (_, i) => `line-${i + 1}`);
      writeFileSync(file, lines.join("\n") + "\n", "utf8");
      const result = await callRead(session.client, { path: "big.txt" });
      expectOk(result);
      const text = textOf(result);
      const firstLine = text.split("\n")[0] ?? "";
      expect(firstLine).toContain("第 1-2000 行，共 2100 行");
      expect(firstLine).toContain("offset=2001");
      expect(text).toMatch(/2000\tline-2000/);
      expect(text).not.toContain("line-2001");

      const small = await callRead(session.client, { path: "big.txt", limit: 1 });
      expect(textOf(small).split("\n")[0]).toContain("offset=2");
      expect(textOf(small)).toMatch(/1\tline-1/);
    },
  );

  it(
    "普通长行完整返回；单行超字节上限时中间行停在上一行，首行摘录前 2000 字符并在头部引导续读",
    { timeout: 15_000 },
    async () => {
      const normal = path.join(root, "normal-5k.txt");
      const long5k = "z".repeat(5_000);
      writeFileSync(normal, `${long5k}\n`, "utf8");
      const normalRes = await callRead(session.client, { path: "normal-5k.txt" });
      expectOk(normalRes);
      expect(textOf(normalRes)).toContain(long5k);

      const file = path.join(root, "minified-single-line.js");
      writeFileSync(file, "var x = '" + "a".repeat(80_000) + "';\nconst secondLine = 2;\n", "utf8");
      const result = await callRead(session.client, { path: "minified-single-line.js" });
      expectOk(result);
      const text = textOf(result);
      const header = text.split("\n")[0] ?? "";
      expect(header).toContain("超过字节上限");
      expect(header).toContain("字节");
      expect(header).toContain("offset=2");
      expect(header).not.toContain("用 limit 缩小范围");
      const bodyLine = text.split("\n")[1] ?? "";
      expect(bodyLine).toContain("1\tvar x = '");
      expect(bodyLine.length).toBeLessThan(2_100);
      expect(text).not.toContain("';");

      const midFile = path.join(root, "mid-oversized.js");
      writeFileSync(midFile, "const a = 1;\n" + "b".repeat(80_000) + "\nconst c = 3;\n", "utf8");
      const midRes = await callRead(session.client, { path: "mid-oversized.js" });
      expectOk(midRes);
      const midHeader = textOf(midRes).split("\n")[0] ?? "";
      expect(midHeader).toContain("第 1-1 行，共 3 行");
      expect(midHeader).toContain("offset=2");
      expect(textOf(midRes)).toContain("const a = 1;");
      expect(textOf(midRes)).not.toContain("bbbbbb");
    },
  );

  it(
    "read 自动剥离文件头单个 UTF-8 BOM 并拦截含 NUL 字节的二进制文件与非 UTF-8 文件",
    { timeout: 15_000 },
    async () => {
      const bomFile = path.join(root, "with-bom.txt");
      writeFileSync(bomFile, Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from("首行\n\uFEFF次行\n", "utf8")]));
      const bomRes = await callRead(session.client, { path: "with-bom.txt" });
      expectOk(bomRes);
      const bomLines = textOf(bomRes).split("\n");
      expect(bomLines[0]).toContain("UTF-8 BOM");
      expect(bomLines[0]).not.toContain("CRLF");
      expect(bomLines[1]).toBe("     1\t首行");
      expect(bomLines[2]).toBe("     2\t\uFEFF次行");

      // CRLF 文件按需标注 CRLF，普通无 BOM 的 LF 文件不加额外噪声
      const crlfFile = path.join(root, "with-crlf.txt");
      writeFileSync(crlfFile, "line1\r\nline2\r\n", "utf8");
      const crlfRes = await callRead(session.client, { path: "with-crlf.txt" });
      expectOk(crlfRes);
      expect(textOf(crlfRes).split("\n")[0]).toContain("CRLF");
      expect(textOf(crlfRes).split("\n")[0]).not.toContain("UTF-8 BOM");

      const plainLf = path.join(root, "plain-lf.txt");
      writeFileSync(plainLf, "a\nb\n", "utf8");
      const plainLfRes = await callRead(session.client, { path: "plain-lf.txt" });
      expectOk(plainLfRes);
      expect(textOf(plainLfRes).split("\n")[0]).toBe("[文件 plain-lf.txt | 第 1-2 行，共 2 行]");

      const onlyBom = path.join(root, "only-bom.txt");
      writeFileSync(onlyBom, Buffer.from([0xef, 0xbb, 0xbf]));
      const onlyBomRes = await callRead(session.client, { path: "only-bom.txt" });
      expectOk(onlyBomRes);
      expect(textOf(onlyBomRes)).toContain("空文件");
      expect(textOf(onlyBomRes)).toContain("UTF-8 BOM");

      const nulFile = path.join(root, "nul-binary.dat");
      const nulPayload = Buffer.from("valid-utf8\0tail", "utf8");
      writeFileSync(nulFile, nulPayload);
      const nulRes = await callRead(session.client, { path: "nul-binary.dat" });
      expect(nulRes.isError).toBe(true);
      expect(textOf(nulRes)).toMatch(/二进制|NUL/);
      expect(textOf(nulRes)).toContain(`${nulPayload.length} 字节`);
      expect(textOf(nulRes)).toContain("bash");

      const nonUtf8 = path.join(root, "non-utf8.dat");
      writeFileSync(nonUtf8, Buffer.from([0xff, 0xfe, 0x41, 0x9a]));
      const result = await callRead(session.client, { path: "non-utf8.dat" });
      expect(result.isError).toBe(true);
      const text = textOf(result);
      expect(text).toContain("UTF-8");
      expect(text).not.toContain("\uFFFD");
    },
  );

  it(
    "read 传入目录路径时自动按「目录优先带 / + 字母序」分页列直属子项，支持 '.' 且空串仍报错",
    { timeout: 15_000 },
    async () => {
      const dir = path.join(root, "list-demo");
      mkdirSync(path.join(dir, "ZDir"), { recursive: true });
      mkdirSync(path.join(dir, "adir"), { recursive: true });
      mkdirSync(path.join(dir, ".hidden-dir"), { recursive: true });
      writeFileSync(path.join(dir, ".env.example"), "K=1\n", "utf8");
      writeFileSync(path.join(dir, "b.txt"), "b\n", "utf8");
      writeFileSync(path.join(dir, "A.txt"), "a\n", "utf8");
      writeFileSync(path.join(dir, "adir", "child.txt"), "nested\n", "utf8");

      // 空串仍报 path 不能为空
      const emptyPath = await callRead(session.client, { path: "   " });
      expect(emptyPath.isError).toBe(true);
      expect(textOf(emptyPath)).toContain("path 不能为空");

      // "." 列出沙箱根
      const rootList = await callRead(session.client, { path: "." });
      expectOk(rootList);
      expect(textOf(rootList).split("\n")[0]).toMatch(/^\[目录 \. \| 第 1-/);
      expect(textOf(rootList)).toContain("list-demo/");

      // 子目录排序与非递归（目录头注明包含隐藏与 gitignore 条目）
      const subList = await callRead(session.client, { path: "list-demo" });
      expectOk(subList);
      const lines = textOf(subList).split("\n");
      expect(lines[0]).toBe("[目录 list-demo | 第 1-6 项，共 6 项（包含隐藏与 gitignore 条目）]");
      expect(lines.slice(1)).toEqual([
        ".hidden-dir/",
        "adir/",
        "ZDir/",
        ".env.example",
        "A.txt",
        "b.txt",
      ]);

      // 负 offset 报错
      const negRes = await callRead(session.client, { path: "list-demo", offset: -1 });
      expect(negRes.isError).toBe(true);
      expect(textOf(negRes)).toContain("负");

      // offset 超出末尾返回 0 项不回退、不拼 0-0
      const beyondRes = await callRead(session.client, { path: "list-demo", offset: 99 });
      expectOk(beyondRes);
      expect(textOf(beyondRes)).toContain("共 6 项");
      expect(textOf(beyondRes)).toContain("offset=99");
      expect(textOf(beyondRes)).not.toContain("0-0");

      // 空目录
      mkdirSync(path.join(root, "empty-subdir"), { recursive: true });
      const emptyDirRes = await callRead(session.client, { path: "empty-subdir" });
      expectOk(emptyDirRes);
      expect(textOf(emptyDirRes)).toContain("共 0 项");
      expect(textOf(emptyDirRes)).not.toContain("0-0");

      // 默认 200 项分页 + 续读
      const pagedDir = path.join(root, "paged-205");
      mkdirSync(pagedDir, { recursive: true });
      for (let i = 1; i <= 205; i++) {
        writeFileSync(path.join(pagedDir, `item-${String(i).padStart(3, "0")}.txt`), "x", "utf8");
      }
      const p1 = await callRead(session.client, { path: "paged-205" });
      expectOk(p1);
      expect(textOf(p1).split("\n")[0]).toBe(
        "[目录 paged-205 | 第 1-200 项，共 205 项（包含隐藏与 gitignore 条目）；用 offset=201 继续]",
      );
      const p2 = await callRead(session.client, { path: "paged-205", offset: 201 });
      expectOk(p2);
      expect(textOf(p2).split("\n")[0]).toBe(
        "[目录 paged-205 | 第 201-205 项，共 205 项（包含隐藏与 gitignore 条目）]",
      );
    },
  );

  it(
    "read 同目录单文件唯一 canonical（弯引号/NBSP）静默恢复并在首行注明真实路径；多候选或目录不静默改读，edit 不静默改读",
    { timeout: 15_000 },
    async () => {
      const dir = path.join(root, "canon-demo");
      mkdirSync(dir, { recursive: true });
      // 含窄不换行空格 \u202F 与弯单引号 \u2019 的文件
      const realName = "Screenshot\u202F2026\u2019s.txt";
      writeFileSync(path.join(dir, realName), "canonical-hit\n", "utf8");

      const okRes = await callRead(session.client, { path: "canon-demo/Screenshot 2026's.txt" });
      expectOk(okRes);
      const okLines = textOf(okRes).split("\n");
      expect(okLines[0]).toContain(`canon-demo/${realName}`);
      expect(okLines[0]).toContain("自动匹配");
      expect(okLines[1]).toContain("canonical-hit");

      // edit 不做静默改读
      const editMiss = (await session.client.callTool({
        name: "edit",
        arguments: {
          path: "canon-demo/Screenshot 2026's.txt",
          old_string: "canonical-hit",
          new_string: "changed",
        },
      })) as ToolResult;
      expect(editMiss.isError).toBe(true);
      expect(textOf(editMiss)).toContain("不存在");

      // 同目录存在 >=2 个 canonical 命中时不静默改读
      const ambDir = path.join(root, "canon-ambig");
      mkdirSync(ambDir, { recursive: true });
      writeFileSync(path.join(ambDir, "note\u00A01.txt"), "a\n", "utf8");
      writeFileSync(path.join(ambDir, "note\u202F1.txt"), "b\n", "utf8");
      const ambRes = await callRead(session.client, { path: "canon-ambig/note 1.txt" });
      expect(ambRes.isError).toBe(true);
      expect(textOf(ambRes)).toContain("不存在");

      // 命中目标为目录时不静默改读
      mkdirSync(path.join(ambDir, "dir\u202Fname"), { recursive: true });
      const dirRes = await callRead(session.client, { path: "canon-ambig/dir name" });
      expect(dirRes.isError).toBe(true);
      expect(textOf(dirRes)).toContain("不存在");
    },
  );

  it(
    "read 目标不存在时给出最多 3 条 Did you mean 建议，不静默改读且不经由越界链接泄露",
    { timeout: 15_000 },
    async () => {
      const dir = path.join(root, "dym-src");
      mkdirSync(dir, { recursive: true });
      writeFileSync(path.join(dir, "config.ts"), "export const a = 1;\n", "utf8");
      writeFileSync(path.join(dir, "config.js"), "export const a = 1;\n", "utf8");
      writeFileSync(path.join(dir, "configure.ts"), "export const b = 2;\n", "utf8");
      writeFileSync(path.join(dir, "config-extra.ts"), "export const c = 3;\n", "utf8");

      // 拼错文件名
      const typoFile = await callRead(session.client, { path: "dym-src/confgi.ts" });
      expect(typoFile.isError).toBe(true);
      const errText = textOf(typoFile);
      expect(errText).toContain("Did you mean");
      expect(errText).toContain("dym-src/config.ts");
      const suggestions = errText
        .split("\n")
        .filter((line) => line.startsWith("- "));
      expect(suggestions.length).toBeGreaterThanOrEqual(1);
      expect(suggestions.length).toBeLessThanOrEqual(3);

      // 拼错子目录名：同时提示首个缺失目录与最近存在父目录
      const typoDir = await callRead(session.client, { path: "dym-scr/config.ts" });
      expect(typoDir.isError).toBe(true);
      const typoDirText = textOf(typoDir);
      expect(typoDirText).toContain("Did you mean");
      expect(typoDirText).toContain("dym-src/");
      expect(typoDirText).toContain("首个缺失目录：dym-scr");
      expect(typoDirText).toContain("最近存在父目录：.");
      // 非越界报错统一使用相对正斜杠路径，不回显沙箱根绝对路径
      expect(typoDirText).not.toContain(root);
      expect(typoDirText).toContain("dym-scr/config.ts");

      // 多级缺失父目录：点明首个缺失目录与最近存在父目录
      const deepMissing = await callRead(session.client, { path: "dym-src/no-sub/deep/file.ts" });
      expect(deepMissing.isError).toBe(true);
      const deepText = textOf(deepMissing);
      expect(deepText).toContain("首个缺失目录：dym-src/no-sub");
      expect(deepText).toContain("最近存在父目录：dym-src");
      expect(deepText).not.toContain(root);

      // 必填 path 传字面量 "null" / "undefined" 不静默回退到沙箱根
      const literalNull = await callRead(session.client, { path: "null" });
      expect(literalNull.isError).toBe(true);
      expect(textOf(literalNull)).toContain("null");

      // 报错文本超过 4 KB 时做 UTF-8 安全中间截断，绝不切碎中文
      const { truncateMiddleUtf8, MAX_ERROR_BYTES } = await import("../src/errorFormat.js");
      const longCn = `开头：${"汉".repeat(2000)}：结尾`;
      const trunc = truncateMiddleUtf8(longCn, MAX_ERROR_BYTES);
      expect(Buffer.byteLength(trunc, "utf8")).toBeLessThanOrEqual(MAX_ERROR_BYTES);
      expect(trunc).toContain("... 已省略 ");
      expect(trunc).toContain(" 字节 ...");
      expect(trunc.startsWith("开头：汉")).toBe(true);
      expect(trunc.endsWith("汉：结尾")).toBe(true);
      expect(trunc).not.toContain("\uFFFD");

      // 协议层超长盘符相对路径报错经 4 KB 截断
      const hugeDriveBad = `C:${"汉".repeat(2000)}`;
      const driveTrunc = await callRead(session.client, { path: hugeDriveBad });
      expect(driveTrunc.isError).toBe(true);
      expect(Buffer.byteLength(textOf(driveTrunc), "utf8")).toBeLessThanOrEqual(MAX_ERROR_BYTES);
      expect(textOf(driveTrunc)).toContain("... 已省略 ");
    },
  );

  it(
    "write 整文件覆盖，内容按 UTF-8 编码，保留传入的换行风格",
    { timeout: 15_000 },
    async () => {
      const target = "crlf.txt";
      const written = await callWrite(session.client, {
        path: target,
        content: "第一行\r\nsecond line\r\n",
      });
      expectOk(written);
      expect(readFileSync(path.join(root, target))).toEqual(
        Buffer.from("第一行\r\nsecond line\r\n", "utf8"),
      );

      const overwrite = await callWrite(session.client, { path: target, content: "only" });
      expectOk(overwrite);
      expect(readFileSync(path.join(root, target), "utf8")).toBe("only");
    },
  );

  it(
    "写入的父目录不存在时自动创建沙箱内缺失目录并成功落盘",
    { timeout: 15_000 },
    async () => {
      const result = await callWrite(session.client, {
        path: "auto-dir/deep/child.txt",
        content: "nested-content",
      });
      expectOk(result);
      expect(readFileSync(path.join(root, "auto-dir", "deep", "child.txt"), "utf8")).toBe(
        "nested-content",
      );
    },
  );

  it(
    "父路径上某一段是已存在的普通文件时拒绝写入且不破坏原文件",
    { timeout: 15_000 },
    async () => {
      const blocker = path.join(root, "parent-is-file.txt");
      writeFileSync(blocker, "original", "utf8");
      const result = await callWrite(session.client, {
        path: "parent-is-file.txt/nested/child.txt",
        content: "x",
      });
      expect(result.isError).toBe(true);
      expect(textOf(result)).toMatch(/文件|目录/);
      expect(readFileSync(blocker, "utf8")).toBe("original");
    },
  );

  it(
    "越界路径一律拒绝，错误信息说明被拒绝的路径",
    { timeout: 20_000 },
    async (t) => {
      // .. 跳出
      const dotdot = await callWrite(session.client, { path: "../escape.txt", content: "x" });
      expect(dotdot.isError).toBe(true);
      expect(textOf(dotdot)).toContain("escape.txt");
      expect(existsSync(path.join(root, "..", "escape.txt"))).toBe(false);

      // 绝对路径指向根外
      const absOutside = await callRead(session.client, {
        path: path.join(root, "..", "outside-abs.txt"),
      });
      expect(absOutside.isError).toBe(true);
      expect(textOf(absOutside)).toContain("outside-abs.txt");

      // 符号链接指向根外（无特权时退回 junction，同样覆盖真实路径解析）
      writeFileSync(path.join(outside, "target.txt"), "secret", "utf8");
      const escaped = makeEscapeLink(root, outside);
      if (escaped) {
        const readEscape = await callRead(session.client, { path: escaped.readPath });
        expect(readEscape.isError).toBe(true);
        // 错误信息里带被拒绝的路径（绝对路径形式，分隔符跟随平台）
        expect(textOf(readEscape)).toContain(path.basename(escaped.readPath));

        const writeEscape = await callWrite(session.client, { path: escaped.writePath, content: "x" });
        expect(writeEscape.isError).toBe(true);
        expect(textOf(writeEscape)).toContain(path.basename(escaped.writePath));

        // 逃逸目录链接下的深层缺失目录也不能在根外被自动创建
        const escapeParent = path.posix.dirname(escaped.writePath.replace(/\\/g, "/"));
        if (escapeParent && escapeParent !== ".") {
          const nestedEscape = await callWrite(session.client, {
            path: `${escapeParent}/should-not-create/deep.txt`,
            content: "x",
          });
          expect(nestedEscape.isError).toBe(true);
          expect(textOf(nestedEscape)).toContain("越界");
          expect(existsSync(path.join(outside, "should-not-create"))).toBe(false);
        }
      } else {
        t.skip();
      }
    },
  );

  it(
    "根目录本身不可写",
    { timeout: 15_000 },
    async () => {
      const dot = await callWrite(session.client, { path: ".", content: "x" });
      expect(dot.isError).toBe(true);
      expect(textOf(dot)).toContain("根目录");

      const absRoot = await callWrite(session.client, { path: root, content: "x" });
      expect(absRoot.isError).toBe(true);
      expect(textOf(absRoot)).toContain("根目录");
    },
  );

  it(
    "路径解析对跨平台正斜杠与 Windows 反斜杠正确处理",
    { timeout: 20_000 },
    async () => {
      mkdirSync(path.join(root, "sub"), { recursive: true });
      const targetPath = process.platform === "win32" ? "sub\\back.txt" : "sub/back.txt";
      const written = await callWrite(session.client, { path: targetPath, content: "路径内容" });
      expectOk(written);
      expect(existsSync(path.join(root, "sub", "back.txt"))).toBe(true);

      const absNative = await callRead(session.client, {
        path: path.join(root, "sub", "back.txt"),
      });
      expectOk(absNative);
      expect(textOf(absNative)).toContain("路径内容");

      const forwardSlash = await callRead(session.client, {
        path: root.replace(/\\/g, "/") + "/sub/back.txt",
      });
      expectOk(forwardSlash);
      expect(textOf(forwardSlash)).toContain("路径内容");

      // .. 留在根内时放行（Windows 额外覆盖反斜杠分隔符）
      const dotdotPath = process.platform === "win32" ? "sub\\..\\crlf.txt" : "sub/../crlf.txt";
      const inner = await callRead(session.client, { path: dotdotPath });
      expectOk(inner);
      expect(textOf(inner)).toContain("only");
    },
  );

  it(
    "write 区分已新建与已覆盖，并在覆写带 UTF-8 BOM 的文件时保留单个 BOM",
    { timeout: 15_000 },
    async () => {
      const target = "create-vs-overwrite.txt";
      const created = await callWrite(session.client, { path: target, content: "v1" });
      expectOk(created);
      expect(textOf(created)).toContain("已新建");
      expect(textOf(created)).toContain(target);
      expect(textOf(created)).toContain("2 字节");
      expect(textOf(created)).toContain("共 1 行");
      // 新建文件不额外加 BOM
      expect(readFileSync(path.join(root, target))).toEqual(Buffer.from("v1", "utf8"));

      const overwritten = await callWrite(session.client, { path: target, content: "v2\nline2\n" });
      expectOk(overwritten);
      expect(textOf(overwritten)).toContain("已覆盖");
      expect(textOf(overwritten)).toContain(target);
      expect(textOf(overwritten)).toContain("9 字节");
      expect(textOf(overwritten)).toContain("共 2 行");

      const emptyWrite = await callWrite(session.client, { path: "empty-write.txt", content: "" });
      expectOk(emptyWrite);
      expect(textOf(emptyWrite)).toContain("共 0 行");

      // 带 UTF-8 BOM 的已有文件：覆写无 BOM 内容时保留单个 BOM
      const bomFile = path.join(root, "with-bom.txt");
      const BOM = Buffer.from([0xef, 0xbb, 0xbf]);
      writeFileSync(bomFile, Buffer.concat([BOM, Buffer.from("old-bom", "utf8")]));

      const keepBom = await callWrite(session.client, { path: "with-bom.txt", content: "new-body" });
      expectOk(keepBom);
      expect(textOf(keepBom)).toContain("已覆盖");
      expect(readFileSync(bomFile)).toEqual(Buffer.concat([BOM, Buffer.from("new-body", "utf8")]));

      // 传入内容本身已带 BOM 时不重复叠加
      const noDoubleBom = await callWrite(session.client, {
        path: "with-bom.txt",
        content: "\uFEFFalready-bom",
      });
      expectOk(noDoubleBom);
      expect(readFileSync(bomFile)).toEqual(
        Buffer.concat([BOM, Buffer.from("already-bom", "utf8")]),
      );
    },
  );

  it(
    "所有路径类工具均拒绝异盘与同盘 Windows 盘符相对路径（如 C:sub / D:sub）",
    { timeout: 25_000 },
    async () => {
      const rootDrive = /^[A-Za-z]:/.test(root) ? root[0]!.toUpperCase() : "C";
      const otherDrive = rootDrive === "C" ? "D" : "C";
      const candidates = [`${otherDrive}:sub`, `${rootDrive}:sub`, `${rootDrive.toLowerCase()}:foo/bar`];

      for (const badPath of candidates) {
        const rRead = await callRead(session.client, { path: badPath });
        expect(rRead.isError).toBe(true);
        expect(textOf(rRead)).toContain("盘符相对路径");

        const rWrite = await callWrite(session.client, { path: badPath, content: "x" });
        expect(rWrite.isError).toBe(true);
        expect(textOf(rWrite)).toContain("盘符相对路径");

        const rEdit = (await session.client.callTool({
          name: "edit",
          arguments: { path: badPath, old_string: "a", new_string: "b" },
        })) as ToolResult;
        expect(rEdit.isError).toBe(true);
        expect(textOf(rEdit)).toContain("盘符相对路径");

        const rGlob = (await session.client.callTool({
          name: "glob",
          arguments: { pattern: "*.txt", path: badPath },
        })) as ToolResult;
        expect(rGlob.isError).toBe(true);
        expect(textOf(rGlob)).toContain("盘符相对路径");

        const rGrep = (await session.client.callTool({
          name: "grep",
          arguments: { pattern: "foo", path: badPath },
        })) as ToolResult;
        expect(rGrep.isError).toBe(true);
        expect(textOf(rGrep)).toContain("盘符相对路径");

        const rBash = (await session.client.callTool({
          name: "bash",
          arguments: { command: "pwd", cwd: badPath },
        })) as ToolResult;
        expect(rBash.isError).toBe(true);
        expect(textOf(rBash)).toContain("盘符相对路径");

        const rJob = (await session.client.callTool({
          name: "job_start",
          arguments: { command: "pwd", cwd: badPath },
        })) as ToolResult;
        expect(rJob.isError).toBe(true);
        expect(textOf(rJob)).toContain("盘符相对路径");
      }
    },
  );

  it(
    "stdio 模式未注入公网地址回调时读取位图返回可读无隧道提示",
    { timeout: 15_000 },
    async () => {
      const imgPath = path.join(root, "stdio-sample.png");
      writeFileSync(
        imgPath,
        Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d]),
      );
      const res = await callRead(session.client, { path: "stdio-sample.png" });
      expectOk(res);
      const text = textOf(res);
      expect(text).toContain("[媒体 stdio-sample.png | image/png |");
      expect(text).toContain("未启用公网隧道");
      expect(text).not.toContain("/media/");
    },
  );
});
