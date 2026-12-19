/**
 * macOS (aarch64-apple-darwin) 交叉 clippy 门禁：
 * - 在 macOS 宿主或配置了 `CC_aarch64_apple_darwin` 交叉 C 工具链时，检查整个 `crates/` 工作区；
 * - 在 Windows / Linux 无 Darwin C 工具链环境下（`ring` / `libsqlite3-sys` 需 Darwin clang），
 *   检查纯 Rust 跨平台核心 crate（`nexus-executor` + `nexus-tray`），其余 C 依赖 crate 由 Codemagic macOS 构建全量兜底。
 */
import { spawnSync } from "node:child_process";

const hasDarwinCc =
  process.platform === "darwin" ||
  Boolean((process.env.CC_aarch64_apple_darwin || "").trim());

const args = [
  "clippy",
  "--manifest-path",
  "crates/Cargo.toml",
  ...(hasDarwinCc ? [] : ["-p", "nexus-executor", "-p", "nexus-tray"]),
  "--target",
  "aarch64-apple-darwin",
  "--all-targets",
  "--",
  "-D",
  "warnings",
];

if (!hasDarwinCc) {
  console.log(
    "[lint:rs:macos] 非 macOS 宿主且未配置 CC_aarch64_apple_darwin，交叉检查纯 Rust crate（nexus-executor、nexus-tray）..."
  );
}

const res = spawnSync("cargo", args, { stdio: "inherit" });
process.exit(res.status ?? 1);
