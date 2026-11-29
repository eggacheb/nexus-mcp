import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

/**
 * 是否跑在 SEA 单文件产物里。
 * 打包产物是 CJS，`require` 在作用域内；开发态是 ESM，`typeof require` 为 undefined。
 */
function detectSea(): boolean {
  try {
    if (typeof require !== "function") return false;
    const sea = require("node:sea") as { isSea?: () => boolean } | undefined;
    return sea?.isSea?.() === true;
  } catch {
    return false;
  }
}

/** 开发态的仓库根：dist/ 的上一级。CJS 产物里 import.meta 是空的，退回 exe 目录 */
function devRoot(): string {
  try {
    return path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  } catch {
    return path.dirname(process.execPath);
  }
}

export const isPackaged = detectSea();

/**
 * 程序二进制目录：打包后是可执行文件所在目录（用于定位同目录 nexus-executor），
 * 开发态是仓库根。macOS 打包态下 `.app/Contents/MacOS/` 保持只读，不写入运行期数据。
 */
export const appRoot = isPackaged ? path.dirname(process.execPath) : devRoot();

/** macOS 单目录收口路径：`~/Library/Application Support/nexus-mcp`（ADR-0014） */
export function macosAppSupportDir(homeDir: string = os.homedir()): string {
  return path.posix.join(homeDir, "Library", "Application Support", "nexus-mcp");
}

/**
 * 解析默认运行期数据目录：
 * - Windows（开发态与打包态）：与 `appRoot` 一致；
 * - macOS 打包态：收口于 `~/Library/Application Support/nexus-mcp/`（绝不写入 `.app/Contents/MacOS/`）；
 * - macOS / Linux 开发态：沿用仓库根 `appRoot`，保持本地开发与既有测试兼容。
 */
export function resolveDefaultDataDir(options?: {
  platform?: NodeJS.Platform;
  packaged?: boolean;
  appRootDir?: string;
  homeDir?: string;
}): string {
  const platform = options?.platform ?? process.platform;
  const packaged = options?.packaged ?? isPackaged;
  const root = options?.appRootDir ?? appRoot;
  if (packaged && platform === "darwin") {
    return macosAppSupportDir(options?.homeDir);
  }
  return root;
}

/** 默认数据目录（供 config.json、oauth-store.json、logs/ 与默认 workspace/ 复用） */
export const dataDir = resolveDefaultDataDir();
