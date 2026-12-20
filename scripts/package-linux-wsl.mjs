#!/usr/bin/env node
/**
 * Linux x64 无头服务端 + 工作节点打包入口（本机 WSL2 零成本编译打包）：
 * - 在 Windows 宿主上通过 wsl.exe 调用 Linux Rust 工具链直接编译 nexus-server / nexus-node / nexus-executor
 *   并产出 release/nexus-mcp-headless-<version>-linux-x64.tar.gz 与 SHA256SUMS-linux-x64.txt（无需 WSL 内安装 Node.js）
 * - 在 Linux 环境中直接执行 `node scripts/package.mjs --headless-only`
 */
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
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

function readVersion() {
  const pkg = JSON.parse(readFileSync(path.join(rootDir, "package.json"), "utf8"));
  return String(pkg.version || "0.0.0").trim();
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

  const version = readVersion();
  const wslRepo = toWslPath(rootDir);
  const archiveName = `nexus-mcp-headless-${version}-linux-x64.tar.gz`;
  const sumsName = "SHA256SUMS-linux-x64.txt";
  const skipBuild = extraArgs.includes("--skip-build");
  const safeRepo = wslRepo.replace(/'/g, "'\\''");

  const targetDir = (process.env.NEXUS_LINUX_TARGET_DIR || "/tmp/nexus-mcp-linux-target").replace(/'/g, "'\\''");
  const lines = [
    "set -euo pipefail",
    'export PATH="$HOME/.cargo/bin:$PATH"',
    `cd '${safeRepo}'`,
    `TARGET_DIR='${targetDir}'`,
    'STAGE_DIR="/tmp/nexus-mcp-linux-stage"',
    ...(skipBuild
      ? []
      : [
          'CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --manifest-path crates/Cargo.toml -p nexus-server -p nexus-node -p nexus-executor',
        ]),
    'rm -rf "$STAGE_DIR" && mkdir -p "$STAGE_DIR" release',
    'cp "$TARGET_DIR/release/nexus-server" "$TARGET_DIR/release/nexus-node" "$TARGET_DIR/release/nexus-executor" "$STAGE_DIR/"',
    'chmod 0755 "$STAGE_DIR/nexus-server" "$STAGE_DIR/nexus-node" "$STAGE_DIR/nexus-executor"',
    `tar -czf "release/${archiveName}" -C "$STAGE_DIR" nexus-server nexus-node nexus-executor`,
    `(cd release && sha256sum "${archiveName}" > "${sumsName}")`,
    `echo "Linux 无头精简包完成: release/${archiveName}"`,
  ];

  console.log(`== 通过 WSL2 编译并打包 Linux x64 无头精简包 (${wslRepo})`);
  execFileSync("wsl.exe", ["--", "bash", "-s"], {
    input: `${lines.join("\n")}\n`,
    stdio: ["pipe", "inherit", "inherit"],
  });
}

const isEntrypoint = process.argv[1] && path.resolve(process.argv[1]) === __filename;
if (isEntrypoint) {
  main();
}
