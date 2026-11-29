/**
 * macOS (darwin-arm64) 打包子模块：
 * 1. 构建 Node SEA 协议层（codesign --remove-signature -> postject --macho-segment-name NODE_SEA -> codesign --sign -）
 * 2. 程序化生成 1024x1024 高分辨率源图并经 sips + iconutil 合成 nexus-mcp.icns
 * 3. 组装 Nexus MCP.app（三件套 + Info.plist + nexus-mcp.icns）并完成 ad-hoc 签名
 * 4. 经 ditto 打出 nexus-mcp-<ver>-darwin-arm64.zip 与独立校验和 SHA256SUMS-darwin-arm64.txt
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { deflateSync } from "node:zlib";

export interface MacOsPackagePaths {
  root: string;
  buildDir: string;
  stageDir: string;
  seaDir: string;
  releaseDir: string;
  version: string;
  stageOnly: boolean;
}

export const MACOS_APP_BUNDLE_NAME = "Nexus MCP.app";
export const MACOS_ICON_FILE = "nexus-mcp.icns";
export const MACOS_CHECKSUM_FILE = "SHA256SUMS-darwin-arm64.txt";

export function macosZipName(version: string): string {
  return `nexus-mcp-${version}-darwin-arm64.zip`;
}

/** 生成 Nexus MCP.app/Contents/Info.plist：隐藏 Dock 图标并声明 TCC 目录访问说明 */
export function renderMacOsInfoPlist(version: string): string {
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Nexus MCP</string>
  <key>CFBundleDisplayName</key>
  <string>Nexus MCP</string>
  <key>CFBundleIdentifier</key>
  <string>com.nexus-mcp.tray</string>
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
  <string>13.0</string>
  <key>LSUIElement</key>
  <true/>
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

function crc32(buf: Buffer): number {
  let crc = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    crc ^= buf[i]!;
    for (let j = 0; j < 8; j++) {
      crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, data: Buffer): Buffer {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const typeBuf = Buffer.from(type, "ascii");
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBuf, data])), 0);
  return Buffer.concat([len, typeBuf, data, crcBuf]);
}

/**
 * 纯 Node 生成高分辨率（默认 1024×1024）PNG 品牌图标（深蓝底圆角方框 + 青白连接节点），
 * 避免放大 64×64 低分辨率图标。
 */
export function renderHighResIconPng(size = 1024): Buffer {
  const raw = Buffer.alloc((size * 4 + 1) * size);
  const half = size / 2;
  const corner = size * 0.22;
  const margin = size * 0.08;
  const innerHalf = half - margin;
  const ringR = size * 0.24;
  const ringThickness = size * 0.055;
  const dotR = size * 0.09;

  for (let y = 0; y < size; y++) {
    const rowOff = y * (size * 4 + 1);
    raw[rowOff] = 0; // filter None
    for (let x = 0; x < size; x++) {
      const px = rowOff + 1 + x * 4;
      const dx = Math.abs(x - half + 0.5);
      const dy = Math.abs(y - half + 0.5);
      const qx = Math.max(dx - (innerHalf - corner), 0);
      const qy = Math.max(dy - (innerHalf - corner), 0);
      const sdf = Math.hypot(qx, qy) - corner;
      if (sdf > 1) continue;

      const alpha = sdf <= -1 ? 255 : Math.round(((1 - sdf) / 2) * 255);
      // 背景渐变：深靛蓝 (#132347) -> 亮青蓝 (#1d4ed8)
      const t = (x + y) / (2 * size);
      let r = Math.round(19 + (29 - 19) * t);
      let g = Math.round(35 + (78 - 35) * t);
      let b = Math.round(71 + (216 - 71) * t);

      const distCenter = Math.hypot(x - half + 0.5, y - half + 0.5);
      const onRing = Math.abs(distCenter - ringR) <= ringThickness / 2;
      const onCore = distCenter <= dotR;
      if (onRing || onCore) {
        r = 240;
        g = 249;
        b = 255;
      }

      raw[px] = r;
      raw[px + 1] = g;
      raw[px + 2] = b;
      raw[px + 3] = alpha;
    }
  }

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", deflateSync(raw, { level: 6 })),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

function buildIcns(workDir: string, outIcnsPath: string): void {
  const basePng = path.join(workDir, "icon-1024.png");
  const iconsetDir = path.join(workDir, "nexus-mcp.iconset");
  rmSync(iconsetDir, { recursive: true, force: true });
  mkdirSync(iconsetDir, { recursive: true });
  writeFileSync(basePng, renderHighResIconPng(1024));

  const sizes: Array<[number, string]> = [
    [16, "icon_16x16.png"],
    [32, "icon_16x16@2x.png"],
    [32, "icon_32x32.png"],
    [64, "icon_32x32@2x.png"],
    [128, "icon_128x128.png"],
    [256, "icon_128x128@2x.png"],
    [256, "icon_256x256.png"],
    [512, "icon_256x256@2x.png"],
    [512, "icon_512x512.png"],
    [1024, "icon_512x512@2x.png"],
  ];
  for (const [px, filename] of sizes) {
    execFileSync("sips", ["-z", String(px), String(px), basePng, "--out", path.join(iconsetDir, filename)], {
      stdio: "ignore",
    });
  }
  execFileSync("iconutil", ["-c", "icns", iconsetDir, "-o", outIcnsPath], { stdio: "inherit" });
}

export async function packageMacOs(
  opts: MacOsPackagePaths,
  bundleToCjs: () => Promise<string>,
  step: (msg: string) => void,
  requireFile: (file: string, hint: string) => void,
): Promise<void> {
  if (process.arch !== "arm64") {
    throw new Error(`按 ADR-0014 仅官方支持 darwin-arm64 打包，当前架构为 ${process.arch}`);
  }

  const traySrc = path.join(opts.root, "crates", "target", "release", "nexus-mcp");
  const execSrc = path.join(opts.root, "crates", "target", "release", "nexus-executor");
  requireFile(path.join(opts.root, "dist", "index.js"), "先运行 npm run build。");
  requireFile(execSrc, "先运行 npm run build。");
  requireFile(traySrc, "先运行 npm run build（含 build:tray）。");

  rmSync(opts.stageDir, { recursive: true, force: true });
  rmSync(opts.seaDir, { recursive: true, force: true });
  mkdirSync(opts.seaDir, { recursive: true });
  mkdirSync(opts.releaseDir, { recursive: true });

  const appBundle = path.join(opts.stageDir, MACOS_APP_BUNDLE_NAME);
  const macOsDir = path.join(appBundle, "Contents", "MacOS");
  const resourcesDir = path.join(appBundle, "Contents", "Resources");
  mkdirSync(macOsDir, { recursive: true });
  mkdirSync(resourcesDir, { recursive: true });

  const bundle = await bundleToCjs();

  step("生成 macOS SEA blob");
  const blob = path.join(opts.seaDir, "sea-prep.blob");
  const seaConfig = path.join(opts.seaDir, "sea-config.json");
  writeFileSync(
    seaConfig,
    `${JSON.stringify(
      { main: bundle, output: blob, disableExperimentalSEAWarning: true, useCodeCache: false },
      null,
      2,
    )}\n`,
    "utf8",
  );
  execFileSync(process.execPath, ["--experimental-sea-config", seaConfig], { stdio: "inherit" });
  requireFile(blob, "SEA blob 没有生成，当前 Node 可能不支持 SEA。");

  step("注入 NODE_SEA_BLOB 并完成 ad-hoc 签名（nexus-server）");
  const serverDst = path.join(macOsDir, "nexus-server");
  copyFileSync(process.execPath, serverDst);
  chmodSync(serverDst, 0o755);
  execFileSync("codesign", ["--remove-signature", serverDst], { stdio: "inherit" });

  const { inject } = await import("postject");
  await inject(serverDst, "NODE_SEA_BLOB", readFileSync(blob), {
    sentinelFuse: "NODE_SEA_FUSE_fce680ab2cc467b6e072b8b5df1996b2",
    machoSegmentName: "NODE_SEA",
  });
  execFileSync("codesign", ["--force", "--sign", "-", serverDst], { stdio: "inherit" });

  step("拷入托盘宿主与执行器并执行 ad-hoc 签名");
  const trayDst = path.join(macOsDir, "nexus-mcp");
  const execDst = path.join(macOsDir, "nexus-executor");
  copyFileSync(traySrc, trayDst);
  copyFileSync(execSrc, execDst);
  chmodSync(trayDst, 0o755);
  chmodSync(execDst, 0o755);
  execFileSync("codesign", ["--force", "--sign", "-", trayDst], { stdio: "inherit" });
  execFileSync("codesign", ["--force", "--sign", "-", execDst], { stdio: "inherit" });

  step("生成高分辨率 .icns 与 Info.plist");
  buildIcns(opts.seaDir, path.join(resourcesDir, MACOS_ICON_FILE));
  writeFileSync(
    path.join(appBundle, "Contents", "Info.plist"),
    renderMacOsInfoPlist(opts.version),
    "utf8",
  );
  execFileSync("codesign", ["--force", "--sign", "-", appBundle], { stdio: "inherit" });

  if (opts.stageOnly) {
    console.log(`\nmacOS 最小三件套构建完成：${appBundle}`);
    return;
  }

  step("使用 ditto 打包 darwin-arm64.zip 与独立校验和");
  const zipName = macosZipName(opts.version);
  const zipPath = path.join(opts.releaseDir, zipName);
  rmSync(zipPath, { force: true });
  execFileSync("ditto", ["-c", "-k", "--keepParent", appBundle, zipPath], { stdio: "inherit" });
  requireFile(zipPath, "macOS zip 没有生成。");

  const zipBytes = readFileSync(zipPath);
  const digest = createHash("sha256").update(zipBytes).digest("hex");
  const checksumPath = path.join(opts.releaseDir, MACOS_CHECKSUM_FILE);
  writeFileSync(checksumPath, `${digest}  ${zipName}\n`, "utf8");

  const mb = `${(zipBytes.length / 1024 / 1024).toFixed(1)}MB`;
  console.log(`\n完成，版本 ${opts.version} (darwin-arm64)`);
  console.log(`- app:      ${appBundle}`);
  console.log(`- zip:      ${zipPath} (${mb})`);
  console.log(`- checksum: ${checksumPath}`);
}
