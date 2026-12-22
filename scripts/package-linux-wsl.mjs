#!/usr/bin/env node
/**
 * Linux x64 无头服务端 + 工作节点打包入口（本机 WSL2 零成本编译打包）：
 * - 在 Windows 宿主上通过 wsl.exe 调用 Linux Rust 工具链直接编译 nexus-server / nexus-node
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

const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

function readVersion() {
  const pkg = JSON.parse(readFileSync(path.join(rootDir, "package.json"), "utf8"));
  const version = String(pkg.version || "").trim();
  if (!SEMVER_RE.test(version)) {
    throw new Error(`package.json 版本号不合法：${version}`);
  }
  return version;
}

export function buildWslHeadlessScript({ version, wslRepo, targetDir, skipBuild = false }) {
  const cleanVersion = String(version ?? "").trim();
  if (!SEMVER_RE.test(cleanVersion)) {
    throw new Error(`版本号不合法，拒绝拼接 WSL 打包脚本：${version}`);
  }
  const archiveName = `nexus-mcp-headless-${cleanVersion}-linux-x64.tar.gz`;
  const sumsName = "SHA256SUMS-linux-x64.txt";
  const safeRepo = String(wslRepo).replace(/'/g, "'\\''");
  const safeTargetDir = String(targetDir || "/tmp/nexus-mcp-linux-target").replace(/'/g, "'\\''");

  return [
    "set -euo pipefail",
    'export PATH="$HOME/.cargo/bin:$PATH"',
    `cd '${safeRepo}'`,
    `TARGET_DIR='${safeTargetDir}'`,
    'STAGE_DIR="/tmp/nexus-mcp-linux-stage"',
    ...(skipBuild
      ? []
      : [
          'CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --manifest-path crates/Cargo.toml -p nexus-server -p nexus-node',
        ]),
    'rm -rf "$STAGE_DIR" && mkdir -p "$STAGE_DIR" release',
    'cp "$TARGET_DIR/release/nexus-server" "$TARGET_DIR/release/nexus-node" "$STAGE_DIR/"',
    'chmod 0755 "$STAGE_DIR/nexus-server" "$STAGE_DIR/nexus-node"',
    'if command -v objdump >/dev/null 2>&1; then',
    '  MAX_GLIBC=$(objdump -T "$STAGE_DIR/nexus-server" "$STAGE_DIR/nexus-node" | grep -o "GLIBC_[0-9.]*" | sort -V | tail -n 1 || true)',
    '  if [ -n "$MAX_GLIBC" ]; then',
    '    echo "Linux 无头产物最高依赖符号: $MAX_GLIBC"',
    '    HIGHEST=$(printf "GLIBC_2.39\\n%s\\n" "$MAX_GLIBC" | sort -V | tail -n 1)',
    '    if [ "$HIGHEST" != "GLIBC_2.39" ]; then',
    '      echo "警告: 当前 WSL 构建环境产出的 $MAX_GLIBC 高于文档声明基线 GLIBC_2.39，请同步核对 README.md 与 scripts/release.mjs" >&2',
    '      exit 1',
    '    fi',
    '  fi',
    'else',
    '  echo "提示: WSL 环境未安装 binutils (objdump)，已跳过 GLIBC 符号上限校验" >&2',
    'fi',
    `tar -czf "release/${archiveName}" -C "$STAGE_DIR" nexus-server nexus-node`,
    `(cd release && sha256sum "${archiveName}" > "${sumsName}")`,
    `echo "Linux 无头精简包完成: release/${archiveName}"`,
  ].join("\n");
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
  const skipBuild = extraArgs.includes("--skip-build");
  const targetDir = process.env.NEXUS_LINUX_TARGET_DIR || "/tmp/nexus-mcp-linux-target";
  const script = buildWslHeadlessScript({ version, wslRepo, targetDir, skipBuild });

  console.log(`== 通过 WSL2 编译并打包 Linux x64 无头精简包 (${wslRepo})`);
  execFileSync("wsl.exe", ["--", "bash", "-s"], {
    input: `${script}\n`,
    stdio: ["pipe", "inherit", "inherit"],
  });
}

const isEntrypoint = process.argv[1] && path.resolve(process.argv[1]) === __filename;
if (isEntrypoint) {
  main();
}
