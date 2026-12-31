#!/usr/bin/env node
/**
 * 三平台发布打包与隔离成品冒烟脚本（纯 Rust + Tauri 2 + React 19）：
 *   node scripts/package.mjs [--stage-only] [--smoke] [--headless-only] [--skip-build]
 *
 * - Windows (x64): 组装桌面 2 二进制（nexus-mcp.exe / nexus-server.exe，内置执行器与 --mode node），
 *   产出 NSIS 安装包 nexus-mcp_<ver>_x64-setup.exe、桌面绿色包 nexus-mcp-<ver>-win64.zip
 *   与 SHA256SUMS.txt。
 * - macOS (darwin-arm64): 组装 Nexus MCP.app（2 二进制 + icon.icns + Info.plist + ad-hoc 签名），
 *   产出 nexus-mcp-<ver>-darwin-arm64.zip 与 SHA256SUMS-darwin-arm64.txt。
 * - Linux (x64): 默认同时产出桌面端 nexus-mcp-<ver>-linux-x64.tar.gz（含 nexus-mcp + nexus-server + 图标与 .desktop 入口）
 *   与无头精简包 nexus-mcp-headless-<ver>-linux-x64.tar.gz（x86_64-unknown-linux-musl 全静态，含 nexus-server + nexus-node）
 *   及 SHA256SUMS-linux-x64.txt；传入 --headless-only 时仅构建无头精简包。
 * - --smoke: 在独立临时目录与两个互异随机端口上拉起成品 nexus-server，
 *   验证 /health、MCP initialize 与 tools/list，退出前树杀子进程树并清理临时目录，绝不触碰线上运行目录。
 */
import { execFileSync, execSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

process.env.NODE_USE_ENV_PROXY = process.env.NODE_USE_ENV_PROXY ?? "1";

const __filename = fileURLToPath(import.meta.url);
const rootDir = path.resolve(path.dirname(__filename), "..");
const buildDir = path.join(rootDir, "build");
const stageDir = path.join(buildDir, "package");
const headlessStageDir = path.join(buildDir, "package-headless");
const releaseDir = path.join(rootDir, "release");

const MACOS_APP_BUNDLE_NAME = "Nexus MCP.app";
const MACOS_ICON_FILE = "nexus-mcp.icns";
const NSIS_URL =
  "https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.11/nsis-3.11.zip";
const NSIS_SHA256 = "c7d27f780ddb6cffb4730138cd1591e841f4b7edb155856901cdf5f214394fa1";

function step(message) {
  console.log(`\n== ${message}`);
}

function fail(message) {
  console.error(`\n打包失败：${message}`);
  process.exit(1);
}

function requireFile(file, hint) {
  if (!existsSync(file)) fail(`缺少 ${file}。${hint}`);
}

function readVersion(root = rootDir) {
  const pkg = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));
  const version = String(pkg.version ?? "").trim();
  if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(version)) {
    fail(`package.json 版本号不合法：${version}`);
  }
  return version;
}

export function parsePackageArgs(argv) {
  const opts = {
    stageOnly: false,
    smoke: false,
    headlessOnly: false,
    skipBuild: false,
  };
  for (const arg of argv) {
    if (arg === "--stage-only") opts.stageOnly = true;
    else if (arg === "--smoke") opts.smoke = true;
    else if (arg === "--headless-only") opts.headlessOnly = true;
    else if (arg === "--skip-build") opts.skipBuild = true;
    else fail(`未知参数：${arg}`);
  }
  return opts;
}

export function resolvePackageArtifactNames(version) {
  return {
    winSetup: `nexus-mcp_${version}_x64-setup.exe`,
    winZip: `nexus-mcp-${version}-win64.zip`,
    winChecksums: "SHA256SUMS.txt",
    macZip: `nexus-mcp-${version}-darwin-arm64.zip`,
    macChecksums: "SHA256SUMS-darwin-arm64.txt",
    linuxDesktopTarGz: `nexus-mcp-${version}-linux-x64.tar.gz`,
    linuxHeadlessTarGz: `nexus-mcp-headless-${version}-linux-x64.tar.gz`,
    linuxChecksums: "SHA256SUMS-linux-x64.txt",
  };
}

export function toWindowsFileVersion(version) {
  const match = /^(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z.-]+)?$/.exec(String(version ?? "").trim());
  if (!match) {
    throw new Error(`无法转换为 Windows 4 段数字版本号：${version}`);
  }
  const parsePart = (raw) => {
    const num = Number.parseInt(raw, 10);
    if (!Number.isInteger(num) || num < 0 || num > 65535) {
      throw new Error(`Windows 版本号段超出 0..65535 范围：${version}`);
    }
    return num;
  };
  return `${parsePart(match[1])}.${parsePart(match[2])}.${parsePart(match[3])}.0`;
}

export function buildMakensisArgs({ version, stageDir: stage, setupPath, nsiScript }) {
  return [
    "/INPUTCHARSET",
    "UTF8",
    `/DAPP_VERSION=${version}`,
    `/DAPP_FILE_VERSION=${toWindowsFileVersion(version)}`,
    `/DSTAGE_DIR=${stage}`,
    `/DOUT_FILE=${setupPath}`,
    nsiScript,
  ];
}

export function renderMacOsInfoPlist(version) {
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Nexus MCP</string>
  <key>CFBundleDisplayName</key>
  <string>Nexus MCP</string>
  <key>CFBundleIdentifier</key>
  <string>com.nexus-mcp.desktop</string>
  <key>CFBundleExecutable</key>
  <string>nexus-mcp</string>
  <key>CFBundleIconFile</key>
  <string>${MACOS_ICON_FILE}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>CFBundleShortVersionString</key>
  <string>${version}</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSDesktopFolderUsageDescription</key>
  <string>nexus-mcp 需要访问桌面目录，仅在您将沙箱根目录指向桌面或其子目录时使用。</string>
  <key>NSDocumentsFolderUsageDescription</key>
  <string>nexus-mcp 需要访问文稿目录，仅在您将沙箱根目录指向文稿或其子目录时使用。</string>
  <key>NSDownloadsFolderUsageDescription</key>
  <string>nexus-mcp 需要访问下载目录，仅在您将沙箱根目录指向下载或其子目录时使用。</string>
</dict>
</plist>
`;
}

function sha256File(filePath) {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function writeGuideTxt(targetDir, version) {
  const guide = [
    `Nexus MCP ${version}`,
    "",
    "快速开始：",
    "1. 双击 nexus-mcp.exe 启动桌面工作台（关闭窗口最小化到托盘）。",
    "2. 首次启动会在同目录生成 config.json 与默认工作区，并在桌面工作台内配置沙箱根目录与隧道。",
    "3. 如需无界面部署或作为远程工作节点运行，请使用同目录下的 nexus-server.exe（或加 --mode node）。",
    "",
  ].join("\r\n");
  writeFileSync(path.join(targetDir, "使用说明.txt"), guide, "utf8");
}

function systemTarWin() {
  return path.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe");
}

async function ensureNsis() {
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
  const nsisExtractDir = path.join(toolsDir, "nsis");
  const zipPath = path.join(toolsDir, "nsis-3.11.zip");
  mkdirSync(nsisExtractDir, { recursive: true });

  step("下载 NSIS 3.11（固定校验和）");
  const response = await fetch(NSIS_URL, { signal: AbortSignal.timeout(120_000) });
  if (!response.ok) fail(`下载 NSIS 失败：HTTP ${response.status}`);
  const buffer = Buffer.from(await response.arrayBuffer());
  const digest = createHash("sha256").update(buffer).digest("hex");
  if (digest !== NSIS_SHA256) fail(`NSIS 压缩包校验和不符：${digest}`);
  writeFileSync(zipPath, buffer);

  step("解压 NSIS 3.11");
  execFileSync(systemTarWin(), ["-xf", zipPath, "-C", nsisExtractDir], { stdio: "inherit" });
  if (!existsSync(makensis)) fail(`解压后仍找不到 makensis.exe: ${makensis}`);
  return makensis;
}

function createZipWin(sourceDir, outZipPath) {
  rmSync(outZipPath, { force: true });
  mkdirSync(path.dirname(outZipPath), { recursive: true });
  execFileSync(systemTarWin(), ["-a", "-cf", outZipPath, "-C", sourceDir, "."], {
    stdio: "inherit",
  });
  requireFile(outZipPath, "Windows zip 未生成。");
}

async function packageWindows(opts, version) {
  if (opts.headlessOnly) {
    fail(
      "无头精简包仅面向 Linux x64 产出；Windows 请直接运行 npm run package 打包桌面端，或运行 npm run package:linux:headless 经 WSL2 构建 Linux 无头包。",
    );
  }
  const names = resolvePackageArtifactNames(version);
  if (!opts.skipBuild) {
    step("编译 Windows 桌面全量产物（build:server + build:desktop）");
    execSync("npm run build", { cwd: rootDir, stdio: "inherit" });
  }

  const serverSrc = path.join(rootDir, "crates", "target", "release", "nexus-server.exe");
  const desktopSrc = path.join(rootDir, "src-tauri", "target", "release", "nexus-mcp.exe");
  requireFile(serverSrc, "请先运行 npm run build:server。");
  requireFile(desktopSrc, "请先运行 npm run build:desktop。");

  step("组装 Windows 桌面 2 二进制暂存目录（build/package）");
  rmSync(stageDir, { recursive: true, force: true });
  mkdirSync(stageDir, { recursive: true });
  copyFileSync(desktopSrc, path.join(stageDir, "nexus-mcp.exe"));
  copyFileSync(serverSrc, path.join(stageDir, "nexus-server.exe"));
  writeGuideTxt(stageDir, version);

  if (opts.stageOnly) {
    console.log(`\nWindows 暂存组装完成：${stageDir}`);
    return;
  }

  mkdirSync(releaseDir, { recursive: true });

  step(`打包桌面绿色便携包 (${names.winZip})`);
  const zipPath = path.join(releaseDir, names.winZip);
  createZipWin(stageDir, zipPath);

  const makensis = await ensureNsis();
  step(`构建 NSIS 安装包 (${names.winSetup})`);
  const setupPath = path.join(releaseDir, names.winSetup);
  rmSync(setupPath, { force: true });
  const nsiScript = path.join(rootDir, "scripts", "installer", "nexus-mcp.nsi");
  execFileSync(
    makensis,
    buildMakensisArgs({ version, stageDir, setupPath, nsiScript }),
    { cwd: rootDir, stdio: "inherit" },
  );
  requireFile(setupPath, "NSIS 安装包未生成。");

  const sumsPath = path.join(releaseDir, names.winChecksums);
  const sumsContent = [
    `${sha256File(setupPath)}  ${names.winSetup}`,
    `${sha256File(zipPath)}  ${names.winZip}`,
    "",
  ].join("\n");
  writeFileSync(sumsPath, sumsContent, "utf8");

  console.log(`\nWindows 打包完成（版本 ${version}）：`);
  console.log(`- setup:    ${setupPath}`);
  console.log(`- zip:      ${zipPath}`);
  console.log(`- checksum: ${sumsPath}`);
}

function packageMacOs(opts, version) {
  if (process.arch !== "arm64") {
    fail(`按 ADR-0014 仅官方支持 darwin-arm64 打包，当前架构为 ${process.arch}`);
  }
  if (opts.headlessOnly) {
    fail("无头精简包仅面向 Linux x64 产出；macOS 请直接运行 npm run package 打包 darwin-arm64 桌面应用。");
  }
  const names = resolvePackageArtifactNames(version);
  if (!opts.skipBuild) {
    step("编译 macOS 桌面全量产物（build:server + build:desktop）");
    execSync("npm run build", { cwd: rootDir, stdio: "inherit" });
  }

  const serverSrc = path.join(rootDir, "crates", "target", "release", "nexus-server");
  const desktopSrc = path.join(rootDir, "src-tauri", "target", "release", "nexus-mcp");
  const iconSrc = path.join(rootDir, "src-tauri", "icons", "icon.icns");
  requireFile(serverSrc, "请先运行 npm run build:server。");
  requireFile(desktopSrc, "请先运行 npm run build:desktop。");
  requireFile(iconSrc, "缺少 src-tauri/icons/icon.icns。");

  step("组装 Nexus MCP.app（2 二进制 + icon.icns + Info.plist + ad-hoc 签名）");
  rmSync(stageDir, { recursive: true, force: true });
  const appBundle = path.join(stageDir, MACOS_APP_BUNDLE_NAME);
  const macOsDir = path.join(appBundle, "Contents", "MacOS");
  const resourcesDir = path.join(appBundle, "Contents", "Resources");
  mkdirSync(macOsDir, { recursive: true });
  mkdirSync(resourcesDir, { recursive: true });

  for (const [src, bin] of [
    [desktopSrc, "nexus-mcp"],
    [serverSrc, "nexus-server"],
  ]) {
    const dst = path.join(macOsDir, bin);
    copyFileSync(src, dst);
    chmodSync(dst, 0o755);
    execFileSync("codesign", ["--force", "--sign", "-", dst], { stdio: "inherit" });
  }

  copyFileSync(iconSrc, path.join(resourcesDir, MACOS_ICON_FILE));
  writeFileSync(
    path.join(appBundle, "Contents", "Info.plist"),
    renderMacOsInfoPlist(version),
    "utf8",
  );
  execFileSync("codesign", ["--force", "--sign", "-", appBundle], { stdio: "inherit" });

  if (opts.stageOnly) {
    console.log(`\nmacOS 暂存组装完成：${appBundle}`);
    return;
  }

  mkdirSync(releaseDir, { recursive: true });
  const zipPath = path.join(releaseDir, names.macZip);
  rmSync(zipPath, { force: true });
  execFileSync("ditto", ["-c", "-k", "--keepParent", appBundle, zipPath], { stdio: "inherit" });
  requireFile(zipPath, "macOS 桌面 zip 未生成。");

  const sumsPath = path.join(releaseDir, names.macChecksums);
  writeFileSync(sumsPath, `${sha256File(zipPath)}  ${names.macZip}\n`, "utf8");

  console.log(`\nmacOS 打包完成（版本 ${version}）：`);
  console.log(`- app:      ${appBundle}`);
  console.log(`- zip:      ${zipPath}`);
  console.log(`- checksum: ${sumsPath}`);
}

function resolveLinuxTarget() {
  const target = process.env.NEXUS_LINUX_TARGET?.trim() || "x86_64-unknown-linux-musl";
  if (!/^[A-Za-z0-9._-]+$/.test(target)) {
    fail(`NEXUS_LINUX_TARGET 格式不合法：${target}`);
  }
  return target;
}

function renderLinuxDesktopEntry(version) {
  return [
    "[Desktop Entry]",
    "Type=Application",
    "Name=Nexus MCP",
    `Comment=Nexus MCP ${version} Desktop Workbench`,
    "Exec=./nexus-mcp",
    "Icon=nexus-mcp",
    "Terminal=false",
    "Categories=Development;Utility;",
    "",
  ].join("\n");
}

function packageLinux(opts, version) {
  const names = resolvePackageArtifactNames(version);
  const target = resolveLinuxTarget();
  const buildEnv = { ...process.env };
  if (target === "x86_64-unknown-linux-musl" && !buildEnv.CC_x86_64_unknown_linux_musl) {
    buildEnv.CC_x86_64_unknown_linux_musl = "musl-gcc";
  }

  if (!opts.skipBuild) {
    step(`编译 Linux x64 无头服务端与工作节点（${target}：nexus-server + nexus-node）`);
    execFileSync(
      "cargo",
      [
        "build",
        "--release",
        "--manifest-path",
        "crates/Cargo.toml",
        "--target",
        target,
        "-p",
        "nexus-server",
        "-p",
        "nexus-node",
      ],
      { cwd: rootDir, env: buildEnv, stdio: "inherit" },
    );
    if (!opts.headlessOnly) {
      step("编译 Linux x64 桌面端（build:desktop）");
      execSync("npm run build:desktop", { cwd: rootDir, stdio: "inherit" });
    }
  }

  const targetOutDir = path.join(rootDir, "crates", "target", target, "release");
  const serverSrc = path.join(targetOutDir, "nexus-server");
  const nodeSrc = path.join(targetOutDir, "nexus-node");
  requireFile(
    serverSrc,
    `请先运行 cargo build --release --manifest-path crates/Cargo.toml --target ${target} -p nexus-server -p nexus-node。`,
  );
  requireFile(
    nodeSrc,
    `请先运行 cargo build --release --manifest-path crates/Cargo.toml --target ${target} -p nexus-server -p nexus-node。`,
  );

  rmSync(headlessStageDir, { recursive: true, force: true });
  mkdirSync(headlessStageDir, { recursive: true });
  for (const [src, bin] of [
    [serverSrc, "nexus-server"],
    [nodeSrc, "nexus-node"],
  ]) {
    const dst = path.join(headlessStageDir, bin);
    copyFileSync(src, dst);
    chmodSync(dst, 0o755);
  }

  let hasDesktopStage = false;
  if (!opts.headlessOnly) {
    const desktopSrc = path.join(rootDir, "src-tauri", "target", "release", "nexus-mcp");
    const iconSrc = path.join(rootDir, "src-tauri", "icons", "128x128.png");
    requireFile(desktopSrc, "请先运行 npm run build:desktop。");
    step("组装 Linux x64 桌面暂存目录（build/package）");
    rmSync(stageDir, { recursive: true, force: true });
    mkdirSync(stageDir, { recursive: true });
    for (const [src, bin] of [
      [desktopSrc, "nexus-mcp"],
      [serverSrc, "nexus-server"],
    ]) {
      const dst = path.join(stageDir, bin);
      copyFileSync(src, dst);
      chmodSync(dst, 0o755);
    }
    if (existsSync(iconSrc)) {
      copyFileSync(iconSrc, path.join(stageDir, "nexus-mcp.png"));
    }
    writeFileSync(path.join(stageDir, "nexus-mcp.desktop"), renderLinuxDesktopEntry(version), "utf8");
    hasDesktopStage = true;
  }

  if (opts.stageOnly) {
    console.log(`\nLinux 暂存组装完成：${hasDesktopStage ? stageDir : headlessStageDir}`);
    return;
  }

  mkdirSync(releaseDir, { recursive: true });
  const headlessTarPath = path.join(releaseDir, names.linuxHeadlessTarGz);
  rmSync(headlessTarPath, { force: true });
  execFileSync("tar", ["-czf", headlessTarPath, "-C", headlessStageDir, "nexus-server", "nexus-node"], {
    stdio: "inherit",
  });
  requireFile(headlessTarPath, "Linux 无头 tar.gz 未生成。");

  const sumLines = [];
  let desktopTarPath = "";
  if (hasDesktopStage) {
    desktopTarPath = path.join(releaseDir, names.linuxDesktopTarGz);
    rmSync(desktopTarPath, { force: true });
    execFileSync("tar", ["-czf", desktopTarPath, "-C", stageDir, "."], {
      stdio: "inherit",
    });
    requireFile(desktopTarPath, "Linux 桌面 tar.gz 未生成。");
    sumLines.push(`${sha256File(desktopTarPath)}  ${names.linuxDesktopTarGz}`);
  }
  sumLines.push(`${sha256File(headlessTarPath)}  ${names.linuxHeadlessTarGz}`);

  const sumsPath = path.join(releaseDir, names.linuxChecksums);
  writeFileSync(sumsPath, `${sumLines.join("\n")}\n`, "utf8");
  console.log(`\nLinux 打包完成（版本 ${version}，headless target=${target}）：`);
  if (desktopTarPath) console.log(`- desktop:  ${desktopTarPath}`);
  console.log(`- headless: ${headlessTarPath}`);
  console.log(`- checksum: ${sumsPath}`);
}

function pickFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      srv.close((err) => (err ? reject(err) : resolve(port)));
    });
  });
}

function httpRequest(port, method, pathname, headers, bodyText, timeoutMs = 4000) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port,
        method,
        path: pathname,
        headers: {
          Host: `127.0.0.1:${port}`,
          ...headers,
          ...(bodyText !== undefined
            ? {
                "Content-Type": "application/json",
                "Content-Length": Buffer.byteLength(bodyText),
              }
            : {}),
        },
        timeout: timeoutMs,
      },
      (res) => {
        let data = "";
        res.setEncoding("utf8");
        res.on("data", (chunk) => {
          data += chunk;
        });
        res.on("end", () => resolve({ status: res.statusCode ?? 0, headers: res.headers, body: data }));
      },
    );
    req.on("timeout", () => req.destroy(new Error("request timeout")));
    req.on("error", reject);
    if (bodyText !== undefined) req.write(bodyText);
    req.end();
  });
}

function treeKillChild(child) {
  if (!child || !child.pid) return;
  try {
    if (process.platform === "win32") {
      execFileSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], {
        stdio: "ignore",
        windowsHide: true,
      });
    } else {
      try {
        process.kill(-child.pid, "SIGTERM");
      } catch {
        process.kill(child.pid, "SIGTERM");
      }
      try {
        child.kill("SIGKILL");
      } catch {
        // already exited
      }
    }
  } catch {
    // ignore
  }
}

async function runPackageSmoke() {
  const binDir =
    process.platform === "darwin"
      ? path.join(stageDir, MACOS_APP_BUNDLE_NAME, "Contents", "MacOS")
      : process.platform === "linux"
        ? headlessStageDir
        : stageDir;
  const serverBin = path.join(binDir, process.platform === "win32" ? "nexus-server.exe" : "nexus-server");
  requireFile(serverBin, "请先运行 npm run package:stage 或 npm run package。");

  const tmpDir = mkdtempSync(path.join(os.tmpdir(), "nexus-pkg-smoke-"));
  const workspaceDir = path.join(tmpDir, "workspace");
  mkdirSync(workspaceDir, { recursive: true });

  const mcpPort = await pickFreePort();
  let panelPort = await pickFreePort();
  while (panelPort === mcpPort) {
    panelPort = await pickFreePort();
  }

  const smokeToken = `smoke_tok_${Date.now()}`;
  const cfgPath = path.join(tmpDir, "config.json");
  writeFileSync(path.join(workspaceDir, "smoke-check.txt"), "nexus-package-smoke-ok", "utf8");
  writeFileSync(
    cfgPath,
    JSON.stringify(
      {
        root: workspaceDir,
        port: mcpPort,
        panelPort,
        token: smokeToken,
        tunnelMode: "none",
        ingressMode: "any",
      },
      null,
      2,
    ),
    "utf8",
  );

  step(`成品隔离冒烟：${serverBin} (mcp=${mcpPort}, panel=${panelPort})`);
  const env = { ...process.env };
  delete env.NEXUS_MCP_CONFIG;
  delete env.NEXUS_MCP_PORT;
  delete env.NEXUS_MCP_PANEL_PORT;
  delete env.NEXUS_MCP_ROOT;
  delete env.NEXUS_MCP_TOKEN;
  delete env.NEXUS_MCP_DATA_DIR;

  const child = spawn(serverBin, ["--config", cfgPath, "--no-panel"], {
    cwd: tmpDir,
    env,
    detached: process.platform !== "win32",
    stdio: ["ignore", "pipe", "pipe"],
    windowsHide: true,
  });

  let stderrBuf = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => {
    stderrBuf += chunk;
  });

  try {
    // 1. 等待 /health
    const deadline = Date.now() + 15_000;
    let healthy = false;
    while (Date.now() < deadline) {
      if (child.exitCode !== null) {
        throw new Error(`成品进程提前退出 (code=${child.exitCode}): ${stderrBuf.slice(-500)}`);
      }
      try {
        const res = await httpRequest(mcpPort, "GET", "/health", {}, undefined, 1000);
        if (res.status === 200) {
          healthy = true;
          break;
        }
      } catch {
        // retry
      }
      await new Promise((r) => setTimeout(r, 150));
    }
    if (!healthy) {
      throw new Error(`等待 /health 超时 (15s)。stderr=${stderrBuf.slice(-500)}`);
    }

    // 2. MCP initialize
    const authHeaders = {
      Authorization: `Bearer ${smokeToken}`,
      Accept: "application/json, text/event-stream",
    };
    const initRes = await httpRequest(
      mcpPort,
      "POST",
      "/mcp",
      authHeaders,
      JSON.stringify({
        jsonrpc: "2.0",
        id: 1,
        method: "initialize",
        params: {
          protocolVersion: "2025-03-26",
          capabilities: {},
          clientInfo: { name: "package-smoke", version: "1.0.0" },
        },
      }),
    );
    if (initRes.status !== 200) {
      throw new Error(`MCP initialize 失败 (${initRes.status}): ${initRes.body.slice(0, 300)}`);
    }
    const sessionId = initRes.headers["mcp-session-id"];
    if (!sessionId || typeof sessionId !== "string") {
      throw new Error("MCP initialize 响应缺少 mcp-session-id 头");
    }

    // 3. MCP tools/list
    const listRes = await httpRequest(
      mcpPort,
      "POST",
      "/mcp",
      { ...authHeaders, "mcp-session-id": sessionId },
      JSON.stringify({
        jsonrpc: "2.0",
        id: 2,
        method: "tools/list",
        params: {},
      }),
    );
    if (listRes.status !== 200 || !listRes.body.includes('"read"')) {
      throw new Error(`MCP tools/list 校验失败 (${listRes.status}): ${listRes.body.slice(0, 300)}`);
    }

    // 4. MCP tools/call (read 验证隔离 root 生效)
    const callRes = await httpRequest(
      mcpPort,
      "POST",
      "/mcp",
      { ...authHeaders, "mcp-session-id": sessionId },
      JSON.stringify({
        jsonrpc: "2.0",
        id: 3,
        method: "tools/call",
        params: { name: "read", arguments: { path: "smoke-check.txt" } },
      }),
    );
    if (callRes.status !== 200 || !callRes.body.includes("nexus-package-smoke-ok")) {
      throw new Error(`MCP tools/call read 校验失败 (${callRes.status}): ${callRes.body.slice(0, 300)}`);
    }

    console.log(`成品隔离冒烟通过：/health=200, initialize=ok, tools/list=ok, read=ok`);
  } finally {
    treeKillChild(child);
    await new Promise((r) => setTimeout(r, 200));
    rmSync(tmpDir, { recursive: true, force: true });
  }
}

async function main() {
  const opts = parsePackageArgs(process.argv.slice(2));
  if (opts.smoke) {
    await runPackageSmoke();
    return;
  }
  const version = readVersion();
  if (process.platform === "win32") {
    await packageWindows(opts, version);
  } else if (process.platform === "darwin") {
    packageMacOs(opts, version);
  } else if (process.platform === "linux") {
    packageLinux(opts, version);
  } else {
    fail(`暂不支持在平台 ${process.platform} 上打包`);
  }
}

const isEntrypoint = process.argv[1] && path.resolve(process.argv[1]) === __filename;
if (isEntrypoint) {
  main().catch((err) => {
    console.error(`打包异常：${err.message}`);
    process.exit(1);
  });
}
