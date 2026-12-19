#!/usr/bin/env node
/**
 * Linux x64 无头服务端 + 工作节点打包入口（本机 WSL2 零成本编译打包）：
 * - 在 Windows 宿主上通过 wsl.exe 进入当前仓库目录执行 `node scripts/package.mjs --headless-only`
 * - 在 Linux 环境中直接执行 `node scripts/package.mjs --headless-only`
 */
import { execFileSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const rootDir = path.resolve(path.dirname(__filename), "..");

export function toWslPath(winPath) {
  const normalized = winPath.replace(/\\/g, "/");
  const match = /^([A-Za-z]):\/(.*)$/.exec(normalized);
  if (!match) return normalized;
  return `/mnt/${match[1].toLowerCase()}/${match[2]}`;
}

function main() {
  const extraArgs = process.argv.slice(2);
  if (process.platform === "linux") {
    execFileSync(process.execPath, [path.join(rootDir, "scripts", "package.mjs"), "--headless-only", ...extraArgs], {
      cwd: rootDir,
      stdio: "inherit",
    });
    return;
  }

  if (process.platform !== "win32") {
    console.error(`package-linux-wsl.mjs 仅支持在 Windows (WSL2) 或 Linux 宿主执行，当前平台：${process.platform}`);
    process.exit(1);
  }

  const wslRepo = toWslPath(rootDir);
  const quotedArgs = extraArgs.map((a) => `'${a.replace(/'/g, "'\\''")}'`).join(" ");
  const cmd = `set -euo pipefail; cd '${wslRepo.replace(/'/g, "'\\''")}'; node scripts/package.mjs --headless-only ${quotedArgs}`.trim();
  console.log(`== 通过 WSL2 编译并打包 Linux x64 无头精简包 (${wslRepo})`);
  execFileSync("wsl.exe", ["--", "bash", "-lc", cmd], { stdio: "inherit" });
}

const isEntrypoint = process.argv[1] && path.resolve(process.argv[1]) === __filename;
if (isEntrypoint) {
  main();
}
