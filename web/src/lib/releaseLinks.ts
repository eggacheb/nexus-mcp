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
  pairCode,
  lanHubUrl,
  serverUrl,
}: {
  version?: string | null;
  pairCode?: string | null;
  lanHubUrl?: string | null;
  serverUrl?: string | null;
}): string {
  const installScriptUrl = "https:" + `//raw.githubusercontent.com/${GITHUB_REPO}/main/scripts/install.sh`;
  const cleanPairCode = pairCode?.trim() || "";
  const cleanServerUrl = serverUrl?.trim() || "";
  const cleanLanHubUrl = lanHubUrl?.trim() || "http://<本机局域网IP>:8787";
  if (cleanPairCode) {
    const serverArg = cleanServerUrl
      ? ` --server '${escapeShSingleQuoted(cleanServerUrl)}'`
      : "";
    return `curl -fsSL ${installScriptUrl} | sh -s -- --mode node${serverArg} --pair '${escapeShSingleQuoted(cleanPairCode)}'`;
  }
  return `curl -fsSL ${installScriptUrl} | sh -s -- --mode node --server '${escapeShSingleQuoted(cleanLanHubUrl)}' --knock`;
}

/**
 * Windows PowerShell 一键下载并配对（或局域网敲门）命令，拉取仓库官方 scripts/install.ps1。
 */
export function buildWindowsHeadlessCommand({
  pairCode,
  lanHubUrl,
  serverUrl,
}: {
  version?: string | null;
  pairCode?: string | null;
  lanHubUrl?: string | null;
  serverUrl?: string | null;
}): string {
  const installScriptUrl = "https:" + `//raw.githubusercontent.com/${GITHUB_REPO}/main/scripts/install.ps1`;
  const cleanPairCode = pairCode?.trim() || "";
  const cleanServerUrl = serverUrl?.trim() || "";
  const cleanLanHubUrl = lanHubUrl?.trim() || "http://<本机局域网IP>:8787";
  if (cleanPairCode) {
    const serverArg = cleanServerUrl
      ? ` -Server '${escapePsSingleQuoted(cleanServerUrl)}'`
      : "";
    return `& ([scriptblock]::Create((irm '${installScriptUrl}'))) -Mode node -Source github${serverArg} -Pair '${escapePsSingleQuoted(cleanPairCode)}'`;
  }
  return `& ([scriptblock]::Create((irm '${installScriptUrl}'))) -Mode node -Source github -Server '${escapePsSingleQuoted(cleanLanHubUrl)}' -Knock`;
}

/**
 * 已安装桌面端（Windows setup / macOS .app / Linux 桌面包）通过内置 nexus-server --mode node 接入的终端命令。
 */
export function buildDesktopNodeCommand({
  os,
  pairCode,
  serverUrl,
  lanHubUrl,
  winPkgKind = "setup",
}: {
  os: ReleaseOs;
  pairCode?: string | null;
  serverUrl?: string | null;
  lanHubUrl?: string | null;
  winPkgKind?: WindowsPackageKind;
}): string {
  const cleanPairCode = pairCode?.trim() || "";
  const cleanServerUrl = serverUrl?.trim() || "";
  const cleanLanHubUrl = lanHubUrl?.trim() || "http://<本机局域网IP>:8787";
  if (os === "windows") {
    const serverArg = cleanServerUrl
      ? `--server '${escapePsSingleQuoted(cleanServerUrl)}' `
      : "";
    const arg = cleanPairCode
      ? `${serverArg}--pair '${escapePsSingleQuoted(cleanPairCode)}'`
      : `--knock '${escapePsSingleQuoted(cleanLanHubUrl)}'`;
    if (winPkgKind === "zip") {
      return `.\\nexus-server.exe --mode node --install ${arg}`;
    }
    return `& "$env:LOCALAPPDATA\\Programs\\nexus-mcp\\nexus-server.exe" --mode node --install ${arg}`;
  }
  const serverArg = cleanServerUrl
    ? `--server '${escapeShSingleQuoted(cleanServerUrl)}' `
    : "";
  const arg = cleanPairCode
    ? `${serverArg}--pair '${escapeShSingleQuoted(cleanPairCode)}'`
    : `--knock '${escapeShSingleQuoted(cleanLanHubUrl)}'`;
  if (os === "macos") {
    return `"$HOME/Applications/Nexus MCP.app/Contents/MacOS/nexus-server" --mode node --install ${arg}`;
  }
  return `./nexus-server --mode node --install ${arg}`;
}


/**
 * Gemini 网页版自定义 MCP 连接器配置页精确固定地址（保持 mcp_url= 为空以唤起手动填写弹窗）。
 */
export const GEMINI_CONNECTOR_URL = "https:" + "//gemini.google.com/customize/connectors?mcp_url=";

export function buildGeminiConnectorUrl(_mcpUrl?: string | null): string {
  return GEMINI_CONNECTOR_URL;
}

/**
 * 推荐写入 Gemini 长期记忆的协作规范提示词（与 README.md 原文一致）。
 */
export const RECOMMENDED_MEMORY_PROMPT = [
  "@Nexus MCP 请将以下 Nexus MCP 协作规范直接存入你的长期记忆（使用 memory_save 保存为工具工作流记忆），后续涉及本机或远端节点文件与命令任务时自动按此执行：",
  "",
  "1. 延迟工具发现：Nexus MCP 的 11 个工具（read/write/edit/bash/glob/grep/job_start/job_output/job_kill/target_bind/file_transfer）位于技能目录之后的第 2 个延迟工具块，且跨轮追问、收到子代理回调或上下文压缩后会退回延迟态。调用前先扫全所有延迟工具块并用 expand_tools 按精确函数名展开；未扫全延迟块并实调 expand_tools 证伪前，不要提示“未挂载连接器”。",
  "2. 主会话绑定与直达链接：主会话首次访问、上下文压缩或空闲超过 30 分钟后恢复访问时先调一次 target_bind（若沙箱环境含 /working_dir/c_<16hex>，一并传入 web_chat_id: \"c_<16hex>\" 与简短中文 web_title），以便桌面端面板聚合会话并生成网页直达链接；若服务已配置命名工作目标，跨轮调用核心工具均显式传入 target_id（未开启强制目标绑定时可传 \"default\" 访问默认工作区，已开启时传已配置的命名目标 ID）。",
  "3. 后台子代理零回合归属：派发需访问仓库的只读子代理时，在任务描述最开头加上当前连接器的 \"@名称 \" 前缀。子代理内连接器工具已预展开（无 expand_tools），要求子代理不要调 target_bind，直接在每次工具调用原样传 target_id: \"<目标ID>#c_<主会话16hex>/<简短角色名>\"（仅默认工作区且未开启强制目标绑定时传 \"default#c_<主会话16hex>/<简短角色名>\"），即可跨并发连接首触自动归入主会话树下。",
  "4. 确认卡串行与单次移动：有先后数据依赖的写、改、删操作分轮串行等待回执；后台子代理运行期间主会话不挂起需网页确认的写入调用（避免子代理完成通知中断待确认卡片），等子代理返回后每轮最多发 1 个需确认调用（可与只读 read/glob/grep/job_output 并行）。跨工作目标移动单文件直接单次调用 file_transfer(..., delete_source: true)。",
  "5. 长任务尾窗与按需切片：耗时构建或全量测试用 job_start 启动，再用 job_output(job_id, tail_only: true, wait_for_exit: true, wait_ms: 50000) 轮询至退出并仅读取末尾 8 KiB 摘要（单次取 50 秒避开网页端约 60 秒请求超时）；查代码先用 glob/grep 定位，再用 read 的 offset/limit（或负 offset 倒读尾部）按需读取，避免大文件或全量日志塞满上下文。",
].join("\n");
