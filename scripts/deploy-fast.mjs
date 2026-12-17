#!/usr/bin/env node
/**
 * 纯 Rust + Vite 前端 极速本地构建与热切换脚本：
 * 1. 构建单文件前端 web/dist/index.html（可通过 --skip-web 跳过）
 * 2. 编译纯 Rust Workspace（nexus-server / nexus-node / nexus-executor / nexus-mcp）
 * 3. 归档至 build/package 并触发本地托盘无感热切换（保留隧道与会话不断线）
 */
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const argv = process.argv.slice(2);
const skipWeb = argv.includes("--skip-web");
const isWin = process.platform === "win32";
const ext = isWin ? ".exe" : "";
let targetDir = process.env.NEXUS_DEPLOY_TARGET?.trim() || "";
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === "--target" && argv[i + 1]) {
    targetDir = argv[++i];
  }
}
if (!targetDir && isWin && existsSync("D:\\Program Files\\nexus-mcp")) {
  targetDir = "D:\\Program Files\\nexus-mcp";
}

function runNode(args) {
  console.log(`\n> node ${args.join(" ")}`);
  execFileSync(process.execPath, args, { cwd: root, stdio: "inherit" });
}

function runCmd(cmd, args) {
  console.log(`\n> ${cmd} ${args.join(" ")}`);
  execFileSync(cmd, args, { cwd: root, stdio: "inherit", shell: isWin });
}

if (!skipWeb) {
  runCmd("pnpm", ["--dir", "web", "build"]);
}

runCmd("cargo", [
  "build",
  "--release",
  "--manifest-path",
  "crates/Cargo.toml",
  "-p",
  "nexus-server",
  "-p",
  "nexus-node",
  "-p",
  "nexus-executor",
]);
runCmd("cargo", ["build", "--release", "--manifest-path", "src-tauri/Cargo.toml"]);

const stageDir = path.join(root, "build", "package");
mkdirSync(stageDir, { recursive: true });
for (const name of ["nexus-server", "nexus-node", "nexus-executor"]) {
  copyFileSync(
    path.join(root, "crates", "target", "release", `${name}${ext}`),
    path.join(stageDir, `${name}${ext}`),
  );
}
copyFileSync(
  path.join(root, "src-tauri", "target", "release", `nexus-mcp${ext}`),
  path.join(stageDir, `nexus-mcp${ext}`),
);

const deployArgs = ["scripts/deploy-local.mjs", "--skip-build", "--skip-smoke"];
if (targetDir) deployArgs.push("--target", targetDir);
runNode(deployArgs);
