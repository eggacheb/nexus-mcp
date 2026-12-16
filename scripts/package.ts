/**
 * 打纯 Rust 发布包：
 * 托盘宿主 (nexus-mcp.exe) + 纯 Rust 主控内嵌前端 (nexus-server.exe) + 纯 Rust 轻量节点 (nexus-node.exe)
 * + 独立执行器 (nexus-executor.exe) + 使用说明，无需 Node.js 运行时或 SEA 注入。
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

process.env.NODE_USE_ENV_PROXY = process.env.NODE_USE_ENV_PROXY ?? "1";

const VERSION = "0.7.0";
const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(scriptDir, "..");
const buildDir = path.join(root, "build");
const stageDir = path.join(buildDir, "package");
const releaseDir = path.join(root, "release");

const APP_NAME = "nexus-mcp";
const TRAY_EXE = `${APP_NAME}.exe`;
const SERVER_EXE = "nexus-server.exe";
const NODE_EXE = "nexus-node.exe";
const EXECUTOR = "nexus-executor.exe";
const GUIDE = "使用说明.txt";
const ZIP_NAME = `${APP_NAME}-${VERSION}-win64.zip`;
const SETUP_NAME = `${APP_NAME}_${VERSION}_x64-setup.exe`;

const NSIS_URL =
  "https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.11/nsis-3.11.zip";
const NSIS_SHA256 = "c7d27f780ddb6cffb4730138cd1591e841f4b7edb155856901cdf5f214394fa1";

function step(message: string): void {
  console.log(`\n== ${message}`);
}

function fail(message: string): never {
  console.error(`\n打包失败：${message}`);
  process.exit(1);
}

function requireFile(file: string, hint: string): void {
  if (!existsSync(file)) fail(`缺少 ${file}。${hint}`);
}

async function ensureNsis(): Promise<string> {
  const fromEnv = process.env.NEXUS_NSIS_DIR?.trim();
  if (fromEnv) {
    const exe = path.join(fromEnv, "makensis.exe");
    if (existsSync(exe)) return exe;
    fail(`NEXUS_NSIS_DIR 指向的目录里没有 makensis.exe: ${fromEnv}`);
  }

  const nsisRoot = path.join(buildDir, "tools", "nsis", "nsis-3.11");
  const makensis = path.join(nsisRoot, "makensis.exe");
  if (existsSync(makensis)) return makensis;

  const toolsDir = path.join(buildDir, "tools");
  const nsisParentDir = path.join(toolsDir, "nsis");
  const zipPath = path.join(toolsDir, "nsis-3.11.zip");
  mkdirSync(nsisParentDir, { recursive: true });

  const cachedOk =
    existsSync(zipPath) &&
    createHash("sha256").update(readFileSync(zipPath)).digest("hex") === NSIS_SHA256;
  if (!cachedOk) {
    step("下载 NSIS 3.11（Tauri bundler 同款）");
    const response = await fetch(NSIS_URL);
    if (!response.ok) fail(`下载 NSIS 失败：HTTP ${response.status}`);
    const buffer = Buffer.from(await response.arrayBuffer());
    const digest = createHash("sha256").update(buffer).digest("hex");
    if (digest !== NSIS_SHA256) fail(`NSIS 压缩包校验和不符：${digest}`);
    writeFileSync(zipPath, buffer);
  }

  step("解压 NSIS");
  execFileSync(
    path.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe"),
    ["-xf", zipPath, "-C", nsisParentDir],
    { stdio: "inherit" },
  );

  if (!existsSync(makensis)) fail(`解压后仍找不到 makensis.exe: ${makensis}`);
  return makensis;
}

function writeRuntimeFiles(): void {
  step("写使用说明");
  writeFileSync(
    path.join(stageDir, GUIDE),
    [
      `${APP_NAME} ${VERSION}（100% 纯 Rust 多节点架构版）—— 三步上手`,
      "",
      `1. 双击「${TRAY_EXE}」，无黑框启动 Tauri 2 跨平台桌面工作台并常驻系统托盘（点右上角关闭自动驻留后台，亦可在浏览器访问本地面板）。`,
      "2. 单机使用开箱即用（进程内 0ms 执行器直调）；多机协作可在面板「设备节点」页：",
      "   - 局域网免码敲门：在其他电脑运行 nexus-node --knock http://<主控局域网IP>:8787，主控面板一键点「允许接入」；",
      "   - 跨网一次性配对码：主控面板生成 nxp1_ 配对码，子节点运行 nexus-node --pair <配对码> 自动建立反向 WebSocket。",
      "3. 公网服务器无头部署：直接运行 nexus-server --mode hub，自带 WebUI、OAuth 2.1 门禁与零落盘跨节点流式管道。",
      "",
    ].join("\r\n"),
    "utf8",
  );
}

function zipStage(): string {
  step("打包 zip");
  const zipPath = path.join(releaseDir, ZIP_NAME);
  rmSync(zipPath, { force: true });
  const script = `Compress-Archive -Path '${stageDir}\\*' -DestinationPath '${zipPath}' -Force`;
  let lastError: unknown;
  for (const shell of ["pwsh", "powershell.exe"]) {
    try {
      execFileSync(shell, ["-NoProfile", "-NonInteractive", "-Command", script], { stdio: "inherit" });
      lastError = undefined;
      break;
    } catch (error) {
      lastError = error;
    }
  }
  if (lastError) throw lastError;
  requireFile(zipPath, "zip 没有生成。");
  return zipPath;
}

function buildInstaller(nsis: string): string {
  step("构建 NSIS 安装包");
  const setupPath = path.join(releaseDir, SETUP_NAME);
  rmSync(setupPath, { force: true });
  execFileSync(
    nsis,
    [
      "/INPUTCHARSET",
      "UTF8",
      `/DAPP_VERSION=${VERSION}`,
      `/DSTAGE_DIR=${stageDir}`,
      `/DOUT_FILE=${setupPath}`,
      path.join(scriptDir, "installer", "nexus-mcp.nsi"),
    ],
    { stdio: "inherit" },
  );
  requireFile(setupPath, "安装包没有生成。");
  return setupPath;
}

async function main(): Promise<void> {
  const stageOnly = process.argv.includes("--stage-only");
  if (process.platform !== "win32") fail(`Windows 打包入口暂不支持平台：${process.platform}`);

  const releaseBinDir = path.join(root, "crates", "target", "release");
  const tauriTraySrc = path.join(root, "src-tauri", "target", "release", TRAY_EXE);
  const legacyTraySrc = path.join(releaseBinDir, TRAY_EXE);
  const traySrc =
    existsSync(tauriTraySrc) || !existsSync(legacyTraySrc) ? tauriTraySrc : legacyTraySrc;
  const serverSrc = path.join(releaseBinDir, SERVER_EXE);
  const nodeSrc = path.join(releaseBinDir, NODE_EXE);
  const execSrc = path.join(releaseBinDir, EXECUTOR);

  requireFile(serverSrc, "请先运行 cargo build --release --manifest-path crates/Cargo.toml。");
  requireFile(nodeSrc, "请先运行 cargo build --release --manifest-path crates/Cargo.toml。");
  requireFile(execSrc, "请先运行 cargo build --release --manifest-path crates/Cargo.toml。");
  requireFile(traySrc, "请先运行 cargo build --release --manifest-path src-tauri/Cargo.toml。");

  rmSync(stageDir, { recursive: true, force: true });
  mkdirSync(stageDir, { recursive: true });
  mkdirSync(releaseDir, { recursive: true });

  step("归档纯 Rust 原生二进制产物");
  copyFileSync(traySrc, path.join(stageDir, TRAY_EXE));
  copyFileSync(serverSrc, path.join(stageDir, SERVER_EXE));
  copyFileSync(nodeSrc, path.join(stageDir, NODE_EXE));
  copyFileSync(execSrc, path.join(stageDir, EXECUTOR));

  const stageNodeDistDir = path.join(stageDir, "node-dist");
  mkdirSync(stageNodeDistDir, { recursive: true });
  copyFileSync(nodeSrc, path.join(stageNodeDistDir, "nexus-node-windows-x86_64.exe"));
  const prebuiltNodeDistDir = path.join(buildDir, "node-dist");
  if (existsSync(prebuiltNodeDistDir)) {
    for (const entry of readdirSync(prebuiltNodeDistDir, { withFileTypes: true })) {
      if (entry.isFile() && entry.name.startsWith("nexus-node-")) {
        copyFileSync(
          path.join(prebuiltNodeDistDir, entry.name),
          path.join(stageNodeDistDir, entry.name),
        );
      }
    }
  }

  writeRuntimeFiles();

  if (stageOnly) {
    console.log(`\n纯 Rust 发布套件归档完成：${stageDir}`);
    console.log(`- 产物: ${[TRAY_EXE, SERVER_EXE, NODE_EXE, EXECUTOR, GUIDE].join("、")}`);
    return;
  }

  const nsis = await ensureNsis();
  const zipPath = zipStage();
  const setupPath = buildInstaller(nsis);

  const mb = (file: string): string => `${(readFileSync(file).length / 1024 / 1024).toFixed(1)}MB`;
  console.log(`\n完成，版本 ${VERSION}`);
  console.log(`- zip:   ${zipPath} (${mb(zipPath)})`);
  console.log(`- setup: ${setupPath} (${mb(setupPath)})`);
}

main().catch((error: unknown) => {
  fail(error instanceof Error ? error.message : String(error));
});
