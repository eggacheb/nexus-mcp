import { useCallback, useEffect, useRef, useState } from "react";
import { apiGet, apiPost } from "../../lib/api";
import type { PairCodePayload } from "../../lib/api";
import {
  buildDesktopNodeCommand,
  buildWindowsHeadlessCommand,
  getReleaseTagUrl,
  resolveReleaseAsset,
  type LinuxPackageKind,
  type ReleaseOs,
  type WindowsPackageKind,
} from "../../lib/releaseLinks";
import { resolvePublicHttpsBaseUrl } from "../../lib/publicUrl";
import { openExternalUrl } from "../../lib/tauriDesktop";
import { isExternalWebUrl } from "../workspace/workspaceUtils";
import { IconCheck, IconCopy, IconDownload, IconExternalLink, IconRefresh } from "../../components/Icons";
import {
  Badge,
  Button,
  CopyButton,
  Modal,
  Segmented,
  TabStage,
  TextInput,
  useToast,
} from "../../components/ui";

export type PairTab = "code" | "lan";
export type InstallOs = ReleaseOs;
export type InstallMethod = "oneline" | "manual";

const PAIR_TAB_ORDER: readonly PairTab[] = ["code", "lan"];
const SAFE_CMD_BASE_URL_RE = /^https?:\/\/[A-Za-z0-9.:\[\]-]+(?:\/[A-Za-z0-9._~\/-]*)?$/;

function sanitizeSafeBaseUrl(raw?: string | null): string {
  if (!raw) return "";
  const cleaned = raw.trim().replace(new RegExp("/+$"), "");
  if (!cleaned || !isExternalWebUrl(cleaned) || !SAFE_CMD_BASE_URL_RE.test(cleaned)) return "";
  return cleaned;
}

export function detectClientOs(): InstallOs {
  if (typeof navigator === "undefined") return "windows";
  const ua = navigator.userAgent;
  if (/Mac/i.test(ua)) return "macos";
  if (/Linux/i.test(ua) && !/Android/i.test(ua)) return "linux";
  return "windows";
}

export function resolveLanEndpoints({
  mcpPort,
  hubUrl,
  lanUrls,
}: {
  mcpPort: number;
  hubUrl: string;
  lanUrls: string[];
}): { detectedLanUrl: string; lanCmdBaseUrl: string; lanDownloadBaseUrl: string } {
  const browserHost = typeof window !== "undefined" ? window.location.hostname : "127.0.0.1";
  const h = browserHost.toLowerCase();
  const browserIsLan =
    Boolean(h) && h !== "localhost" && !h.endsWith(".localhost") && h !== "127.0.0.1" && h !== "::1" && h !== "[::1]";
  const hubIsNonLoopback =
    Boolean(hubUrl) && !/^https?:\/\/(localhost|127\.0\.0\.1|\[::1\])(?::|\/|$)/i.test(hubUrl);
  const firstSafeLan = lanUrls.map(sanitizeSafeBaseUrl).find(Boolean) || "";
  const safeBrowserLan = browserIsLan ? sanitizeSafeBaseUrl(`http://${browserHost}:${mcpPort}`) : "";
  const safeHubLan = hubIsNonLoopback ? sanitizeSafeBaseUrl(hubUrl) : "";
  const detectedLanUrl = firstSafeLan || safeBrowserLan || safeHubLan;
  return {
    detectedLanUrl,
    lanCmdBaseUrl: detectedLanUrl || `http://<本机局域网IP>:${mcpPort}`,
    lanDownloadBaseUrl: detectedLanUrl || `http://127.0.0.1:${mcpPort}`,
  };
}

type DistSourceTier = "public" | "lan" | "github";

interface DistNodeTarget {
  os: string;
  arch: string;
  available?: boolean;
  selfFallback?: boolean;
  filename?: string | null;
  size?: number | null;
  sha256?: string | null;
  downloadPath?: string | null;
  cdnUrl?: string | null;
}

interface DistPackageEntry {
  platform: string;
  kind: string;
  os?: string;
  arch?: string;
  variant?: string;
  filename: string;
  size?: number | null;
  sha256?: string | null;
  downloadPath?: string | null;
  cdnUrl?: string | null;
}

interface DistManifestPayload {
  enabled: boolean;
  hosted: boolean;
  lanBaseUrl?: string | null;
  publicBaseUrl?: string | null;
  cdnBaseUrl?: string | null;
  packages?: DistPackageEntry[];
  nodeTargets?: DistNodeTarget[];
}

function resolveTierBaseUrl({
  effectiveTab,
  existsOnServer,
  nodeDistDisabled,
  relayTunnelActive,
  publicHttpsBase,
  lanBase,
  cdnUrl,
}: {
  effectiveTab: PairTab;
  existsOnServer: boolean;
  nodeDistDisabled: boolean;
  relayTunnelActive: boolean;
  publicHttpsBase: string;
  lanBase: string;
  cdnUrl?: string | null;
}): { tier: DistSourceTier; baseUrl: string; label: string; reason: string } {
  const hasCdn = Boolean(cdnUrl && isExternalWebUrl(cdnUrl));
  if (effectiveTab === "code" && !nodeDistDisabled && !relayTunnelActive && (hasCdn || (existsOnServer && publicHttpsBase))) {
    return { tier: "public", baseUrl: publicHttpsBase, label: "分发源：公网服务端", reason: "" };
  }
  if (!nodeDistDisabled && existsOnServer && lanBase) {
    return { tier: "lan", baseUrl: lanBase, label: "分发源：本地局域网", reason: "" };
  }
  const reason = nodeDistDisabled
    ? "服务端已禁用本地分发"
    : !existsOnServer
      ? "服务端未预置此平台包，已自动回退"
      : "当前无可达服务端地址，已自动回退";
  return { tier: "github", baseUrl: "", label: "分发源：GitHub Releases", reason };
}

function findMatchingNodeTarget(manifest: DistManifestPayload | null, installOs: InstallOs): DistNodeTarget | null {
  if (!manifest?.enabled) return null;
  const targetOs = installOs === "macos" ? "macos" : installOs;
  const list = (manifest.nodeTargets ?? []).filter(
    (t) => t.os === targetOs && t.available === true && Boolean(t.downloadPath || t.cdnUrl)
  );
  if (list.length === 0) return null;
  // 优先匹配 x86_64（Win/Linux）或 aarch64（macOS）
  const preferredArch = installOs === "macos" ? "aarch64" : "x86_64";
  return list.find((t) => t.arch === preferredArch) ?? list[0];
}

function findMatchingPackage(
  manifest: DistManifestPayload | null,
  installOs: InstallOs,
  winPkgKind: WindowsPackageKind,
  linuxPkgKind: LinuxPackageKind
): DistPackageEntry | null {
  if (!manifest?.enabled) return null;
  const wantedVariant =
    installOs === "windows" ? (winPkgKind === "zip" ? "portable" : "setup")
    : installOs === "linux" ? linuxPkgKind
    : "desktop";
  const match = (manifest.packages ?? []).find((p) => {
    const pOs = p.os ?? p.platform.split("-")[0];
    const pVariant = p.variant ?? (p.kind === "desktop-installer" ? "setup" : p.kind === "desktop-archive" ? (pOs === "windows" ? "portable" : "desktop") : p.kind);
    return pOs === installOs && pVariant === wantedVariant && Boolean(p.downloadPath || p.cdnUrl);
  });
  return match ?? null;
}

function toFullAssetUrl(pathOrUrl: string, baseUrl: string): string {
  if (new RegExp("^https?://", "i").test(pathOrUrl)) return pathOrUrl;
  if (!baseUrl) return "";
  return `${baseUrl.replace(new RegExp("/+$"), "")}${pathOrUrl.startsWith("/") ? "" : "/"}${pathOrUrl}`;
}


export interface AddNodeModalProps {
  open: boolean;
  version?: string;
  mcpPort: number;
  hubUrl: string;
  lanUrls: string[];
  nodeDistDisabled?: boolean;
  relayTunnelActive?: boolean;
  onClose: () => void;
}

export function AddNodeModal({
  open,
  version,
  mcpPort,
  hubUrl,
  lanUrls,
  nodeDistDisabled = false,
  relayTunnelActive = false,
  onClose,
}: AddNodeModalProps) {
  const toast = useToast();
  const [pairTab, setPairTab] = useState<PairTab>("code");
  const [installMethod, setInstallMethod] = useState<InstallMethod>("oneline");
  const [installOs, setInstallOs] = useState<InstallOs>(detectClientOs);
  const [winPkgKind, setWinPkgKind] = useState<WindowsPackageKind>("setup");
  const [linuxPkgKind, setLinuxPkgKind] = useState<LinuxPackageKind>("headless");
  const [pairLabel, setPairLabel] = useState("");
  const [pairData, setPairData] = useState<PairCodePayload | null>(null);
  const [pairLoading, setPairLoading] = useState(false);
  const [copiedCmd, setCopiedCmd] = useState(false);
  const [distManifest, setDistManifest] = useState<DistManifestPayload | null>(null);
  const lastIssuedLabelRef = useRef<string>("");
  const wasOpenRef = useRef(false);
  const pairReqSeqRef = useRef(0);

  const issuePairCode = useCallback(
    async (customLabel?: string) => {
      const normalized = customLabel?.trim() || "";
      lastIssuedLabelRef.current = normalized;
      const seq = ++pairReqSeqRef.current;
      setPairLoading(true);
      try {
        const res = await apiPost<PairCodePayload>("/api/nodes/pair-code", {
          label: normalized || undefined,
        });
        if (seq !== pairReqSeqRef.current) return;
        setPairData(res);
      } catch (err) {
        if (seq !== pairReqSeqRef.current) return;
        toast((err as Error).message, "error");
      } finally {
        if (seq === pairReqSeqRef.current) setPairLoading(false);
      }
    },
    [toast]
  );

  const effectiveTab: PairTab = nodeDistDisabled ? "code" : pairTab;

  useEffect(() => {
    if (open && !wasOpenRef.current) {
      setPairTab("code");
      setInstallMethod("oneline");
      setInstallOs(detectClientOs());
      setWinPkgKind("setup");
      setLinuxPkgKind("headless");
      setPairLabel("");
      setPairData(null);
      setCopiedCmd(false);
      lastIssuedLabelRef.current = "";
      void issuePairCode("");
      setDistManifest(null);
      void apiGet<DistManifestPayload>("/api/dist/manifest")
        .then((m) => setDistManifest(m))
        .catch(() => setDistManifest({ enabled: !nodeDistDisabled, hosted: false }));
    } else if (!open && wasOpenRef.current) {
      pairReqSeqRef.current += 1;
      setPairLoading(false);
    }
    wasOpenRef.current = open;
  }, [open, issuePairCode, nodeDistDisabled]);

  useEffect(() => {
    if (!open || effectiveTab !== "code") return;
    const normalized = pairLabel.trim();
    if (normalized === lastIssuedLabelRef.current) return;
    const timer = window.setTimeout(() => void issuePairCode(normalized), 350);
    return () => window.clearTimeout(timer);
  }, [open, effectiveTab, pairLabel, issuePairCode]);

  const { detectedLanUrl, lanCmdBaseUrl } = resolveLanEndpoints({ mcpPort, hubUrl, lanUrls });
  const manifestLanBase = sanitizeSafeBaseUrl(distManifest?.lanBaseUrl);
  const effectiveLanBase = manifestLanBase || detectedLanUrl;
  const githubAsset = resolveReleaseAsset(installOs, version, winPkgKind, linuxPkgKind);
  const publicHttpsBase = resolvePublicHttpsBaseUrl([distManifest?.publicBaseUrl, pairData?.hubUrl, hubUrl]);
  const bindServerUrl =
    effectiveTab === "lan"
      ? (effectiveLanBase || lanCmdBaseUrl)
      : (publicHttpsBase || effectiveLanBase || sanitizeSafeBaseUrl(pairData?.hubUrl) || sanitizeSafeBaseUrl(hubUrl));

  // 逐平台 / 逐包真实存在检测 + 严格三级源优先级：公网服务端 > 本地局域网 > GitHub
  const matchedNodeTarget = findMatchingNodeTarget(distManifest, installOs);
  const matchedPackage = findMatchingPackage(distManifest, installOs, winPkgKind, linuxPkgKind);

  const onelineSource = resolveTierBaseUrl({
    effectiveTab,
    existsOnServer: Boolean(matchedNodeTarget),
    nodeDistDisabled,
    relayTunnelActive,
    publicHttpsBase,
    lanBase: effectiveLanBase,
    cdnUrl: matchedNodeTarget?.cdnUrl,
  });

  const manualSource = resolveTierBaseUrl({
    effectiveTab,
    existsOnServer: Boolean(matchedPackage),
    nodeDistDisabled,
    relayTunnelActive,
    publicHttpsBase,
    lanBase: effectiveLanBase,
    cdnUrl: matchedPackage?.cdnUrl,
  });

  const resolvedPkgUrl =
    manualSource.tier !== "github" && matchedPackage
      ? toFullAssetUrl(matchedPackage.cdnUrl || matchedPackage.downloadPath || "", manualSource.baseUrl)
      : "";
  const hostedAsset =
    manualSource.tier !== "github" && matchedPackage && resolvedPkgUrl
      ? { filename: matchedPackage.filename, downloadUrl: resolvedPkgUrl }
      : null;
  const asset = hostedAsset
    ? { ...githubAsset, fileName: hostedAsset.filename, downloadUrl: hostedAsset.downloadUrl, isDirectLink: true }
    : githubAsset;
  const releasesTagUrl = getReleaseTagUrl(version);
  const isRefreshingPair = pairLoading && Boolean(pairData);
  const shortCode = pairData?.code || "";

  const oneLineCommandText = (() => {
    const isLanKnock = effectiveTab === "lan";
    if (!isLanKnock && !shortCode) return "";

    // 优先级 1 / 2：只有当服务端真实存在当前 OS 的二进制且有对应基地址时，才生成服务端/局域网安装脚本链接
    if (onelineSource.tier !== "github" && onelineSource.baseUrl) {
      if (isLanKnock) {
        return installOs === "windows"
          ? `irm "${onelineSource.baseUrl}/node/install.ps1" | iex`
          : `curl -fsSL "${onelineSource.baseUrl}/node/install.sh" | sh`;
      }
      return installOs === "windows"
        ? `irm "${onelineSource.baseUrl}/node/install.ps1?code=${encodeURIComponent(shortCode)}" | iex`
        : `curl -fsSL "${onelineSource.baseUrl}/node/install.sh?code=${encodeURIComponent(shortCode)}" | sh`;
    }

    // 优先级 3：GitHub Releases 官方回退（绝不生成指向服务端/局域网的失效脚本链接）
    if (installOs === "windows") {
      return buildWindowsHeadlessCommand({
        version,
        serverUrl: isLanKnock ? undefined : (bindServerUrl || undefined),
        lanHubUrl: isLanKnock ? (bindServerUrl || lanCmdBaseUrl) : undefined,
        pairCode: isLanKnock ? undefined : shortCode,
      });
    }
    const serverArg = bindServerUrl ? `--server '${bindServerUrl}'` : "";
    const authArg = isLanKnock ? "--knock" : `--pair '${shortCode}'`;
    const ghArgs = ["--mode node --source github", serverArg, authArg].filter(Boolean).join(" ");
    return `curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install.sh | sh -s -- ${ghArgs}`;
  })();

  const manualBindTitle =
    installOs === "windows"
      ? winPkgKind === "zip"
        ? "第 2 步：在解压目录执行关联命令"
        : "第 2 步：安装 setup 后执行关联命令"
      : installOs === "macos"
        ? "第 2 步：安装桌面版后执行关联命令"
        : "第 2 步：解压后执行关联命令";

  const manualBindCommand =
    effectiveTab === "lan"
      ? buildDesktopNodeCommand({ os: installOs, lanHubUrl: lanCmdBaseUrl, winPkgKind })
      : shortCode
        ? buildDesktopNodeCommand({ os: installOs, pairCode: shortCode, serverUrl: bindServerUrl || undefined, winPkgKind })
        : "";

  const handleCopyMainCmd = async (text: string) => {
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      setCopiedCmd(true);
      window.setTimeout(() => setCopiedCmd(false), 1800);
      toast("已复制安装命令", "success");
    } catch {
      toast("复制失败，请手动复制", "error");
    }
  };

  const handleCopyShortCode = async () => {
    if (!shortCode) return;
    try {
      await navigator.clipboard.writeText(shortCode);
      toast(`已复制配对码 ${shortCode}`, "success");
    } catch {
      toast("复制失败", "error");
    }
  };

  const handleDownloadAsset = async (withPairCode: boolean) => {
    if (!isExternalWebUrl(asset.downloadUrl)) {
      toast("下载地址无效", "error");
      return;
    }
    if (withPairCode && shortCode && navigator.clipboard) {
      await navigator.clipboard.writeText(shortCode).catch(() => undefined);
    }
    const opened = await openExternalUrl(asset.downloadUrl);
    if (!opened) {
      toast("未能拉起系统浏览器，请先复制直链手动打开", "error");
      return;
    }
    toast(
      withPairCode && shortCode ? `已复制配对码 ${shortCode} 并开始下载 ${asset.fileName}` : `已开始下载 ${asset.fileName}`,
      "success"
    );
  };

  const renderDownloadCard = (withPairCode: boolean) => (
    <div className="nx-dl-card">
      <div className="nx-row-between" style={{ gap: 8 }}>
        <div className="nx-row" style={{ gap: 8 }}>
          <span className="nx-strong" style={{ fontSize: 13 }}>
            {installOs === "linux" && linuxPkgKind === "headless" ? "Headless 客户端" : "桌面端安装包"}
          </span>
          <Badge tone={installOs === "linux" && linuxPkgKind === "headless" ? "brand" : "neutral"}>
            {asset.archLabel}
          </Badge>
        </div>
        {installOs === "windows" ? (
          <Segmented
            size="sm"
            value={winPkgKind}
            onChange={setWinPkgKind}
            options={[
              { value: "setup", label: "setup 安装包" },
              { value: "zip", label: "便携 zip" },
            ]}
          />
        ) : installOs === "linux" ? (
          <Segmented
            size="sm"
            value={linuxPkgKind}
            onChange={setLinuxPkgKind}
            options={[
              { value: "headless", label: "Headless" },
              { value: "desktop", label: "桌面端" },
            ]}
          />
        ) : (
          <span className="nx-muted" style={{ fontSize: 12 }}>{asset.kindLabel}</span>
        )}
      </div>

      <div className="nx-muted" style={{ fontSize: 11.5 }}>
        {manualSource.label}{manualSource.reason ? ` · ${manualSource.reason}` : ""}
      </div>
      <div className="nx-dl-card__meta">
        <div className="nx-dl-card__filename">{asset.fileName}</div>
        <div className="nx-dl-card__url">{asset.downloadUrl}</div>
      </div>

      <div className="nx-row-between" style={{ gap: 8 }}>
        <Button
          size="xs"
          variant="ghost"
          onClick={() => {
            void openExternalUrl(releasesTagUrl).then((ok) => {
              if (!ok) toast("未能拉起系统浏览器，请手动访问 GitHub Releases", "error");
            });
          }}
        >
          <IconExternalLink size={13} />
          全部版本
        </Button>
        <div className="nx-row" style={{ gap: 6 }}>
          <CopyButton size="sm" variant="tonal" label="复制直链" text={asset.downloadUrl} />
          <Button
            size="sm"
            variant="primary"
            disabled={withPairCode && !shortCode && pairLoading}
            onClick={() => void handleDownloadAsset(withPairCode)}
          >
            <IconDownload size={14} />
            {withPairCode ? "复制短码并下载" : hostedAsset ? "下载安装包" : "GitHub 直链下载"}
          </Button>
        </div>
      </div>
    </div>
  );

  const renderPairLabelBar = () => (
    <div className="nx-row" style={{ flexWrap: "nowrap", gap: 8 }}>
      <div className="nx-flex-1">
        <TextInput
          id="pair-label-input"
          size="sm"
          value={pairLabel}
          onChange={setPairLabel}
          placeholder="设备备注名（可选，如 家里电脑）"
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.nativeEvent.isComposing) {
              e.preventDefault();
              void issuePairCode(pairLabel);
            }
          }}
        />
      </div>
      <Button
        size="sm"
        disabled={pairLoading}
        title="重新签发 8 位短配对码"
        onClick={() => void issuePairCode(pairLabel)}
      >
        <IconRefresh size={14} className={pairLoading ? "is-spinning" : ""} />
        换码
      </Button>
    </div>
  );

  return (
    <Modal open={open} width={580} title="添加设备" onClose={onClose}>
      <div className="nx-row-between" style={{ gap: 10 }}>
        {nodeDistDisabled ? (
          <Badge tone="neutral">配对码接入</Badge>
        ) : (
          <Segmented
            size="sm"
            value={pairTab}
            onChange={setPairTab}
            options={[
              { value: "code", label: "配对码" },
              { value: "lan", label: "局域网" },
            ]}
          />
        )}
        <Segmented
          size="sm"
          value={installOs}
          onChange={(nextOs) => {
            setInstallOs(nextOs);
            setWinPkgKind("setup");
            setLinuxPkgKind("headless");
          }}
          options={[
            { value: "windows", label: "Windows" },
            { value: "macos", label: "macOS" },
            { value: "linux", label: "Linux" },
          ]}
        />
      </div>

      <div className="an-method-grid" role="radiogroup" aria-label="选择接入方式">
        <button
          type="button"
          role="radio"
          aria-checked={installMethod === "oneline"}
          className={`an-method-card${installMethod === "oneline" ? " is-active" : ""}`}
          onClick={() => setInstallMethod("oneline")}
        >
          <span className="an-method-card__head">
            <span>终端一键接入</span>
            <Badge tone="brand">推荐</Badge>
          </span>
          <span className="an-method-card__desc">
            无需手动下载安装包，复制一行命令自动装好后台节点
          </span>
        </button>

        <button
          type="button"
          role="radio"
          aria-checked={installMethod === "manual"}
          className={`an-method-card${installMethod === "manual" ? " is-active" : ""}`}
          onClick={() => setInstallMethod("manual")}
        >
          <span className="an-method-card__head">
            <span>手动安装桌面版</span>
          </span>
          <span className="an-method-card__desc">
            需要托盘图形界面时使用，分下载 + 关联两步完成
          </span>
        </button>
      </div>

      <TabStage activeKey={effectiveTab} order={PAIR_TAB_ORDER} className="nx-stack">
        {installMethod === "oneline" ? (
          <>
            {effectiveTab === "code" && renderPairLabelBar()}

            {!publicHttpsBase && !relayTunnelActive && !nodeDistDisabled && effectiveTab === "code" && (
              <span className="nx-muted" style={{ fontSize: 12 }}>
                {/^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(?::|\/|$)/i.test(bindServerUrl)
                  ? "当前开发实例仅监听 127.0.0.1 回环端口，仅限本机测试；跨设备接入请开启公网隧道或监听局域网"
                  : "当前尚未配置公网 HTTPS 入口，跨网设备无法连接内网地址，请先开启公网隧道或切到「局域网」"}
              </span>
            )}

            <div className="nx-field">
              <div className="nx-row-between">
                <span className="nx-field-label">
                  {installOs === "windows" ? "在目标设备 PowerShell 粘贴执行" : "在目标设备终端粘贴执行"}
                </span>
                {effectiveTab === "code" && shortCode && (
                  <button
                    type="button"
                    className="an-short-code"
                    title="点击复制 8 位短配对码（10 分钟有效）"
                    onClick={() => void handleCopyShortCode()}
                  >
                    {shortCode}
                  </button>
                )}
              </div>
              <pre
                key={`oneline-${effectiveTab}-${installOs}`}
                className="st-code-block nx-fade-in"
                style={{
                  border: 0,
                  background: "var(--nx-surface2)",
                  opacity: effectiveTab === "code" && isRefreshingPair ? 0.62 : 1,
                  transition: "opacity 160ms ease",
                }}
              >
                {effectiveTab === "code" && !pairData && pairLoading ? "正在生成…" : oneLineCommandText || "-"}
              </pre>
            </div>

            <div className="nx-row-between" style={{ gap: 10 }}>
              <span className="nx-muted" style={{ fontSize: 12 }}>
                {onelineSource.label}{onelineSource.reason ? ` · ${onelineSource.reason}` : ""}
                {effectiveTab === "code" ? " · 短码 10 分钟有效" : " · 局域网免码接入"}
              </span>
              <Button
                size="sm"
                variant="primary"
                disabled={!oneLineCommandText}
                onClick={() => void handleCopyMainCmd(oneLineCommandText)}
              >
                {copiedCmd ? <IconCheck size={14} /> : <IconCopy size={14} />}
                {copiedCmd ? "已复制命令" : "一键复制安装命令"}
              </Button>
            </div>
          </>
        ) : (
          <>
            <div className="nx-field">
              <div className="an-step-head">
                <span className="an-step-title">
                  <span className="ac-guide-step__num">1</span>
                  第 1 步：下载并安装客户端
                </span>
              </div>
              {renderDownloadCard(effectiveTab === "code")}
            </div>

            <div className="nx-field">
              <div className="an-step-head">
                <span className="an-step-title">
                  <span className="ac-guide-step__num">2</span>
                  {manualBindTitle}
                </span>
                <div className="nx-row" style={{ gap: 6 }}>
                  {effectiveTab === "code" && shortCode && (
                    <button
                      type="button"
                      className="an-short-code"
                      title="点击复制 8 位短配对码"
                      onClick={() => void handleCopyShortCode()}
                    >
                      {shortCode}
                    </button>
                  )}
                  {effectiveTab === "code" && (
                    <Button size="xs" variant="ghost" disabled={pairLoading} onClick={() => void issuePairCode(pairLabel)}>
                      <IconRefresh size={12} className={pairLoading ? "is-spinning" : ""} />
                      换码
                    </Button>
                  )}
                  <CopyButton size="xs" variant="tonal" label="复制" text={manualBindCommand} />
                </div>
              </div>
              <pre
                key={`manual-${effectiveTab}-${installOs}-${winPkgKind}-${linuxPkgKind}`}
                className="st-code-block nx-fade-in"
                style={{
                  border: 0,
                  background: "var(--nx-surface2)",
                  opacity: effectiveTab === "code" && isRefreshingPair ? 0.62 : 1,
                  transition: "opacity 160ms ease",
                }}
              >
                {effectiveTab === "code" && !pairData && pairLoading ? "正在生成…" : manualBindCommand || "-"}
              </pre>
            </div>
          </>
        )}
      </TabStage>
    </Modal>
  );
}
