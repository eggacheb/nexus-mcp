#!/usr/bin/env node
/**
 * 自动发现并运行 scripts/*.test.mjs 全部脚本单元测试，避免 package.json 手工枚举漏接。
 */
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const scriptsDir = import.meta.dirname;
const repoRoot = path.resolve(scriptsDir, "..");

const testFiles = fs
  .readdirSync(scriptsDir)
  .filter((name) => name.endsWith(".test.mjs"))
  .sort()
  .map((name) => path.join("scripts", name));

if (testFiles.length === 0) {
  console.error("run-script-tests: 未在 scripts/ 下找到任何 *.test.mjs 文件");
  process.exit(1);
}

const result = spawnSync(process.execPath, ["--test", ...testFiles], {
  cwd: repoRoot,
  stdio: "inherit",
});

process.exit(result.status ?? 1);
