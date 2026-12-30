export type ReleaseOs = "windows" | "macos" | "linux";
export type WindowsPackageKind = "setup" | "zip";
export type LinuxPackageKind = "desktop" | "headless";

export const GITHUB_REPO = "eggacheb/nexus-mcp";
export const GITHUB_RELEASES_LATEST_URL =
  "https:" + `//github.com/${GITHUB_REPO}/releases/latest`;

const U64_MAX = BigInt("18446744073709551615");
const DIGITS_RE = /^\d+$/;
const PRE_SEG_RE = /^[0-9A-Za-z-]+$/;

interface ParsedSemver {
  major: bigint;
  minor: bigint;
  patch: bigint;
  pre: string[];
}

function parseU64(raw: string): bigint | null {
  if (!DIGITS_RE.test(raw)) return null;
  const val = BigInt(raw);
  return val <= U64_MAX ? val : null;
}

function parseSemver(raw?: string | null): ParsedSemver | null {
  const trimmed = String(raw ?? "").trim();
  const stripped =
    trimmed.startsWith("v") || trimmed.startsWith("V")
      ? trimmed.slice(1)
      : trimmed;
  if (!stripped || stripped.length > 64) return null;

  const plusIdx = stripped.indexOf("+");
  const noBuild = plusIdx === -1 ? stripped : stripped.slice(0, plusIdx);
  const dashIdx = noBuild.indexOf("-");
  const core = dashIdx === -1 ? noBuild : noBuild.slice(0, dashIdx);
  const preOpt = dashIdx === -1 ? null : noBuild.slice(dashIdx + 1);

  const parts = core.split(".");
  if (parts.length !== 3) return null;
  const major = parseU64(parts[0]);
  const minor = parseU64(parts[1]);
  const patch = parseU64(parts[2]);
  if (major === null || minor === null || patch === null) return null;

  const pre: string[] = [];
  if (preOpt !== null) {
    if (!preOpt) return null;
    for (const seg of preOpt.split(".")) {
      if (!seg || !PRE_SEG_RE.test(seg)) return null;
      pre.push(seg);
    }
  }
  return { major, minor, patch, pre };
}

export function normalizeReleaseVersion(version?: string | null): string {
  const parsed = parseSemver(version);
  if (!parsed) return "";
  const base = `${parsed.major}.${parsed.minor}.${parsed.patch}`;
  return parsed.pre.length > 0 ? `${base}-${parsed.pre.join(".")}` : base;
}

/**
 * 按 SemVer 2.0.0 规则比较两个版本号（与后端 crates/hub/src/updater.rs 一致）。
 * 任一版本号格式非法时返回 null。
 */
export function compareSemver(
  a?: string | null,
  b?: string | null
): -1 | 0 | 1 | null {
  const pa = parseSemver(a);
  const pb = parseSemver(b);
  if (!pa || !pb) return null;

  if (pa.major !== pb.major) return pa.major < pb.major ? -1 : 1;
  if (pa.minor !== pb.minor) return pa.minor < pb.minor ? -1 : 1;
  if (pa.patch !== pb.patch) return pa.patch < pb.patch ? -1 : 1;

  const aEmpty = pa.pre.length === 0;
  const bEmpty = pb.pre.length === 0;
  if (aEmpty && bEmpty) return 0;
  if (aEmpty) return 1;
  if (bEmpty) return -1;

  const len = Math.min(pa.pre.length, pb.pre.length);
  for (let i = 0; i < len; i += 1) {
    const sa = pa.pre[i];
    const sb = pb.pre[i];
    const na = parseU64(sa);
    const nb = parseU64(sb);
    if (na !== null && nb !== null) {
      if (na !== nb) return na < nb ? -1 : 1;
    } else if (na !== null) {
      return -1;
    } else if (nb !== null) {
      return 1;
    } else if (sa !== sb) {
      return sa < sb ? -1 : 1;
    }
  }
  if (pa.pre.length === pb.pre.length) return 0;
  return pa.pre.length < pb.pre.length ? -1 : 1;
}

/**
 * 判断 current 是否严格低于 minimum（任一版本号非法时返回 false）。
 */
export function isVersionBelow(
  current?: string | null,
  minimum?: string | null
): boolean {
  return compareSemver(current, minimum) === -1;
}

export function getReleaseTagUrl(version?: string | null): string {
  const ver = normalizeReleaseVersion(version);
  return ver
    ? "https:" + `//github.com/${GITHUB_REPO}/releases/tag/v${ver}`
    : GITHUB_RELEASES_LATEST_URL;
}

export interface ReleaseDownloadAsset {
  id: "win-setup" | "win-zip" | "macos-arm64" | "linux-desktop" | "linux-headless";
  os: ReleaseOs;
  archLabel: string;
  kindLabel: string;
  fileName: string;
  downloadUrl: string;
  isDirectLink: boolean;
}

function buildDirectDownloadUrl(ver: string, fileName: string): string {
  return "https:" + `//github.com/${GITHUB_REPO}/releases/download/v${ver}/${fileName}`;
}

export function resolveReleaseAsset(
  os: ReleaseOs,
  version?: string | null,
  winKind: WindowsPackageKind = "setup",
  linuxKind: LinuxPackageKind = "desktop"
): ReleaseDownloadAsset {
  const ver = normalizeReleaseVersion(version);

  if (os === "windows") {
    if (winKind === "zip") {
      const fileName = ver ? `nexus-mcp-${ver}-win64.zip` : "nexus-mcp-win64.zip";
      return {
        id: "win-zip",
        os: "windows",
        archLabel: "x64",
        kindLabel: "绿色便携版",
        fileName,
        downloadUrl: ver ? buildDirectDownloadUrl(ver, fileName) : GITHUB_RELEASES_LATEST_URL,
        isDirectLink: Boolean(ver),
      };
    }
    const fileName = ver ? `nexus-mcp_${ver}_x64-setup.exe` : "nexus-mcp_x64-setup.exe";
    return {
      id: "win-setup",
      os: "windows",
      archLabel: "x64",
      kindLabel: "安装程序 (setup)",
      fileName,
      downloadUrl: ver ? buildDirectDownloadUrl(ver, fileName) : GITHUB_RELEASES_LATEST_URL,
      isDirectLink: Boolean(ver),
    };
  }

  if (os === "macos") {
    const fileName = ver
      ? `nexus-mcp-${ver}-darwin-arm64.zip`
      : "nexus-mcp-darwin-arm64.zip";
    return {
      id: "macos-arm64",
      os: "macos",
      archLabel: "ARM64",
      kindLabel: "Apple Silicon 桌面版",
      fileName,
      downloadUrl: ver ? buildDirectDownloadUrl(ver, fileName) : GITHUB_RELEASES_LATEST_URL,
      isDirectLink: Boolean(ver),
    };
  }

  if (linuxKind === "desktop") {
    const fileName = ver
      ? `nexus-mcp-${ver}-linux-x64.tar.gz`
      : "nexus-mcp-linux-x64.tar.gz";
    return {
      id: "linux-desktop",
      os: "linux",
      archLabel: "x64 · 桌面端",
      kindLabel: "Linux 桌面工作台",
      fileName,
      downloadUrl: ver ? buildDirectDownloadUrl(ver, fileName) : GITHUB_RELEASES_LATEST_URL,
      isDirectLink: Boolean(ver),
    };
  }

  const fileName = ver
    ? `nexus-mcp-headless-${ver}-linux-x64.tar.gz`
    : "nexus-mcp-headless-linux-x64.tar.gz";
  return {
    id: "linux-headless",
    os: "linux",
    archLabel: "x64 · Headless",
    kindLabel: "无头精简包 (musl 静态)",
    fileName,
    downloadUrl: ver ? buildDirectDownloadUrl(ver, fileName) : GITHUB_RELEASES_LATEST_URL,
    isDirectLink: Boolean(ver),
  };
}

function escapeShSingleQuoted(raw: string): string {
  return raw.replace(/[\u0000-\u001f\u007f]/g, "").replace(/'/g, "'\\''");
}

function escapePsSingleQuoted(raw: string): string {
  return raw
    .replace(/[\u0000-\u001f\u007f]/g, "")
    .replace(/['\u2018\u2019\u201a\u201b]/g, (ch) => ch + ch);
}

/**
 * Linux x64 Headless 一键下载并配对（或局域网敲门）命令，直接拉取 GitHub Releases 静态包。
 */
export function buildLinuxHeadlessCommand({
  version,
  pairCode,
  lanHubUrl,
}: {
  version?: string | null;
  pairCode?: string | null;
  lanHubUrl?: string | null;
}): string {
  const asset = resolveReleaseAsset("linux", version, "setup", "headless");
  const cleanPairCode = pairCode?.trim() || "";
  const cleanLanHubUrl = lanHubUrl?.trim() || "http://<本机局域网IP>:8787";
  const tail = cleanPairCode
    ? `--install --pair '${escapeShSingleQuoted(cleanPairCode)}'`
    : `--install --knock '${escapeShSingleQuoted(cleanLanHubUrl)}'`;

  if (asset.isDirectLink) {
    return (
      `mkdir -p "$HOME/.local/share/nexus-mcp-node" && ` +
      `curl -fsSL "${asset.downloadUrl}" | tar -xz -C "$HOME/.local/share/nexus-mcp-node" && ` +
      `"$HOME/.local/share/nexus-mcp-node/nexus-node" ${tail}`
    );
  }

  return (
    `TAG="$(curl -fsSL -o /dev/null -w '%{url_effective}' "${GITHUB_RELEASES_LATEST_URL}" | sed -n 's#.*/tag/\\([^/?#]*\\).*#\\1#p')" && ` +
    `test -n "$TAG" && ` +
    `VER="\${TAG#v}" && ` +
    `mkdir -p "$HOME/.local/share/nexus-mcp-node" && ` +
    `curl -fsSL "https://github.com/${GITHUB_REPO}/releases/download/$TAG/nexus-mcp-headless-$VER-linux-x64.tar.gz" | tar -xz -C "$HOME/.local/share/nexus-mcp-node" && ` +
    `"$HOME/.local/share/nexus-mcp-node/nexus-node" ${tail}`
  );
}

/**
 * 已安装桌面端（Windows setup / macOS .app / Linux 桌面包）通过内置 nexus-server --mode node 接入的终端命令。
 */
export function buildDesktopNodeCommand({
  os,
  pairCode,
  lanHubUrl,
}: {
  os: ReleaseOs;
  pairCode?: string | null;
  lanHubUrl?: string | null;
}): string {
  const cleanPairCode = pairCode?.trim() || "";
  const cleanLanHubUrl = lanHubUrl?.trim() || "http://<本机局域网IP>:8787";
  if (os === "windows") {
    const arg = cleanPairCode
      ? `--pair '${escapePsSingleQuoted(cleanPairCode)}'`
      : `--knock '${escapePsSingleQuoted(cleanLanHubUrl)}'`;
    return `& "$env:LOCALAPPDATA\\Programs\\nexus-mcp\\nexus-server.exe" --mode node --install ${arg}`;
  }
  const arg = cleanPairCode
    ? `--pair '${escapeShSingleQuoted(cleanPairCode)}'`
    : `--knock '${escapeShSingleQuoted(cleanLanHubUrl)}'`;
  if (os === "macos") {
    return `"$HOME/Applications/Nexus MCP.app/Contents/MacOS/nexus-server" --mode node --install ${arg}`;
  }
  return `./nexus-server --mode node --install ${arg}`;
}
