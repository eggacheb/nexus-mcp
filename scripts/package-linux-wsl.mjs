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

export function buildWslHeadlessScript({
  version,
  wslRepo,
  targetDir,
  skipBuild = false,
  target = "x86_64-unknown-linux-musl",
}) {
  const cleanVersion = String(version ?? "").trim();
  if (!SEMVER_RE.test(cleanVersion)) {
    throw new Error(`版本号不合法，拒绝拼接 WSL 打包脚本：${version}`);
  }
  const cleanTarget = String(target || "x86_64-unknown-linux-musl").trim();
  if (!/^[a-z0-9_-]+$/i.test(cleanTarget)) {
    throw new Error(`Rust target 不合法：${target}`);
  }
  const archiveName = `nexus-mcp-headless-${cleanVersion}-linux-x64.tar.gz`;
  const sumsName = "SHA256SUMS-linux-x64.txt";
  const safeRepo = String(wslRepo).replace(/'/g, "'\\''");
  const cleanTargetDir = String(targetDir ?? "").trim();
  const targetDirAssign = cleanTargetDir
    ? `TARGET_DIR='${cleanTargetDir.replace(/'/g, "'\\''")}'`
    : 'TARGET_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/nexus-mcp-linux-target"';

  return [
    "set -euo pipefail",
    'export PATH="$HOME/.cargo/bin:$PATH"',
    `cd '${safeRepo}'`,
    targetDirAssign,
    `RUST_TARGET='${cleanTarget}'`,
    'STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/nexus-mcp-linux-stage.XXXXXX")"',
    "trap 'rm -rf \"$STAGE_DIR\"' EXIT",
    ...(skipBuild
      ? []
      : [
          'if [ "$RUST_TARGET" = "x86_64-unknown-linux-musl" ]; then',
          '  if ! command -v musl-gcc >/dev/null 2>&1; then',
          '    echo "缺少 musl-gcc，请先在 WSL 内执行：sudo apt-get update && sudo apt-get install -y musl-tools" >&2',
          '    exit 1',
          '  fi',
          '  rustup target add x86_64-unknown-linux-musl >/dev/null 2>&1 || true',
          '  export CC_x86_64_unknown_linux_musl="${CC_x86_64_unknown_linux_musl:-musl-gcc}"',
          'fi',
          'mkdir -p "$TARGET_DIR"',
          `CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --manifest-path crates/Cargo.toml --target "${cleanTarget}" -p nexus-server -p nexus-node`,
        ]),
    'mkdir -p release',
    'cp "$TARGET_DIR/$RUST_TARGET/release/nexus-server" "$TARGET_DIR/$RUST_TARGET/release/nexus-node" "$STAGE_DIR/"',
    'chmod 0755 "$STAGE_DIR/nexus-server" "$STAGE_DIR/nexus-node"',
    'if [ "$RUST_TARGET" = "x86_64-unknown-linux-musl" ] && command -v objdump >/dev/null 2>&1; then',
    '  GLIBC_REFS=$(objdump -T "$STAGE_DIR/nexus-server" "$STAGE_DIR/nexus-node" 2>/dev/null | grep -o "GLIBC_[0-9.]*" | head -n 1 || true)',
    '  if [ -n "$GLIBC_REFS" ]; then',
    '    echo "警告: musl 静态产物意外检测到动态 GLIBC 符号 ($GLIBC_REFS)，请检查链接配置" >&2',
    '    exit 1',
    '  fi',
    'fi',
    `tar -czf "release/${archiveName}" -C "$STAGE_DIR" nexus-server nexus-node`,
    "(",
    "  cd release",
    `  NEW_SUM="$(sha256sum "${archiveName}")"`,
    `  TMP_SUMS="$(mktemp ".${sumsName}.tmp.XXXXXX")"`,
    "  trap 'rm -f \"$TMP_SUMS\"' EXIT",
    `  if [ -f "${sumsName}" ]; then`,
    `    awk -v target="${archiveName}" '{ name=$2; sub(/^\\*/, "", name); if (name != target) print $0 }' "${sumsName}" > "$TMP_SUMS"`,
    "  fi",
    '  printf \'%s\\n\' "$NEW_SUM" >> "$TMP_SUMS"',
    `  mv -f "$TMP_SUMS" "${sumsName}"`,
    ")",
    `echo "Linux 无头精简包完成 (${cleanTarget}): release/${archiveName}"`,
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
  const targetDir = process.env.NEXUS_LINUX_TARGET_DIR?.trim() || "";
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
