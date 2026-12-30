export type ReleaseOs = "windows" | "macos" | "linux";
export type WindowsPackageKind = "setup" | "zip";
export type LinuxPackageKind = "desktop" | "headless";

export const GITHUB_REPO = "eggacheb/nexus-mcp";
export const GITHUB_RELEASES_LATEST_URL =
  "https:" + `//github.com/${GITHUB_REPO}/releases/latest`;

const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

export function normalizeReleaseVersion(version?: string | null): string {
  const cleaned = String(version ?? "").trim().replace(/^v/i, "");
  return SEMVER_RE.test(cleaned) ? cleaned : "";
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
  return raw.replace(/'/g, "'\\''");
}

function escapePsSingleQuoted(raw: string): string {
  return raw.replace(/'/g, "''");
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
  const tail = pairCode
    ? `--install --pair '${escapeShSingleQuoted(pairCode)}'`
    : `--install --knock '${escapeShSingleQuoted(lanHubUrl || "http://<本机局域网IP>:8787")}'`;

  if (asset.isDirectLink) {
    return (
      `mkdir -p "$HOME/.local/share/nexus-mcp-node" && ` +
      `curl -fsSL "${asset.downloadUrl}" | tar -xz -C "$HOME/.local/share/nexus-mcp-node" && ` +
      `"$HOME/.local/share/nexus-mcp-node/nexus-node" ${tail}`
    );
  }

  return (
    `TAG="$(curl -fsSL -o /dev/null -w '%{url_effective}' "${GITHUB_RELEASES_LATEST_URL}" | sed 's#.*/tag/##')" && ` +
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
  if (os === "windows") {
    const arg = pairCode
      ? `--pair '${escapePsSingleQuoted(pairCode)}'`
      : `--knock '${escapePsSingleQuoted(lanHubUrl || "http://<本机局域网IP>:8787")}'`;
    return `& "$env:LOCALAPPDATA\\Programs\\nexus-mcp\\nexus-server.exe" --mode node --install ${arg}`;
  }
  const arg = pairCode
    ? `--pair '${escapeShSingleQuoted(pairCode)}'`
    : `--knock '${escapeShSingleQuoted(lanHubUrl || "http://<本机局域网IP>:8787")}'`;
  if (os === "macos") {
    return `"$HOME/Applications/Nexus MCP.app/Contents/MacOS/nexus-server" --mode node --install ${arg}`;
  }
  return `./nexus-server --mode node --install ${arg}`;
}
