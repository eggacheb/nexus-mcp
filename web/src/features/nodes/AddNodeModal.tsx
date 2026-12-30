import { useCallback, useEffect, useRef, useState } from "react";
import { apiPost } from "../../lib/api";
import type { PairCodePayload } from "../../lib/api";
import {
  buildDesktopNodeCommand,
  buildLinuxHeadlessCommand,
  getReleaseTagUrl,
  resolveReleaseAsset,
  type LinuxPackageKind,
  type ReleaseOs,
  type WindowsPackageKind,
} from "../../lib/releaseLinks";
import { openExternalUrl } from "../../lib/tauriDesktop";
import { isExternalWebUrl } from "../workspace/workspaceUtils";
import { IconDownload, IconExternalLink, IconRefresh } from "../../components/Icons";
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

const PAIR_TAB_ORDER: readonly PairTab[] = ["code", "lan"];
const SAFE_CMD_BASE_URL_RE =
  /^https?:\/\/[A-Za-z0-9.\-:\[\]]+(?:\/[A-Za-z0-9._~/-]*)?$/;

function sanitizeSafeBaseUrl(raw?: string | null): string {
  if (!raw) return "";
  const cleaned = raw.trim().replace(/\/+$/, "");
  if (!cleaned || !isExternalWebUrl(cleaned) || !SAFE_CMD_BASE_URL_RE.test(cleaned)) {
    return "";
  }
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
}): {
  detectedLanUrl: string;
  lanCmdBaseUrl: string;
  lanDownloadBaseUrl: string;
} {
  const browserHost = typeof window !== "undefined" ? window.location.hostname : "127.0.0.1";
  const browserHostLower = browserHost.toLowerCase();
  const browserIsLan =
    Boolean(browserHostLower) &&
    browserHostLower !== "localhost" &&
    !browserHostLower.endsWith(".localhost") &&
    browserHostLower !== "127.0.0.1" &&
    browserHostLower !== "::1" &&
    browserHostLower !== "[::1]";
  const hubIsNonLoopback =
    Boolean(hubUrl) &&
    !/(^https?:\/\/)(localhost|127\.0\.0\.1|\[::1\])(?::|\/|$)/i.test(hubUrl);
  const firstSafeLan = lanUrls.map(sanitizeSafeBaseUrl).find(Boolean) || "";
  const safeBrowserLan = browserIsLan
    ? sanitizeSafeBaseUrl(`http://${browserHost}:${mcpPort}`)
    : "";
  const safeHubLan = hubIsNonLoopback ? sanitizeSafeBaseUrl(hubUrl) : "";
  const detectedLanUrl = firstSafeLan || safeBrowserLan || safeHubLan;
  return {
    detectedLanUrl,
    lanCmdBaseUrl: detectedLanUrl || `http://<本机局域网IP>:${mcpPort}`,
    lanDownloadBaseUrl: detectedLanUrl || `http://127.0.0.1:${mcpPort}`,
  };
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
  const [installOs, setInstallOs] = useState<InstallOs>(detectClientOs);
  const [winPkgKind, setWinPkgKind] = useState<WindowsPackageKind>("setup");
  const [linuxPkgKind, setLinuxPkgKind] = useState<LinuxPackageKind>("headless");
  const [pairLabel, setPairLabel] = useState("");
  const [pairData, setPairData] = useState<PairCodePayload | null>(null);
  const [pairLoading, setPairLoading] = useState(false);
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
        if (seq === pairReqSeqRef.current) {
          setPairLoading(false);
        }
      }
    },
    [toast]
  );

  const effectiveTab: PairTab = nodeDistDisabled ? "code" : pairTab;

  useEffect(() => {
    if (open && !wasOpenRef.current) {
      setPairTab("code");
      setInstallOs(detectClientOs());
      setWinPkgKind("setup");
      setLinuxPkgKind("headless");
      setPairLabel("");
      setPairData(null);
      lastIssuedLabelRef.current = "";
      void issuePairCode("");
    } else if (!open && wasOpenRef.current) {
      pairReqSeqRef.current += 1;
      setPairLoading(false);
    }
    wasOpenRef.current = open;
  }, [open, issuePairCode]);

  useEffect(() => {
    if (!open || effectiveTab !== "code") return;
    const normalized = pairLabel.trim();
    if (normalized === lastIssuedLabelRef.current) return;
    const timer = window.setTimeout(() => {
      void issuePairCode(normalized);
    }, 350);
    return () => window.clearTimeout(timer);
  }, [open, effectiveTab, pairLabel, issuePairCode]);

  const { lanCmdBaseUrl } = resolveLanEndpoints({
    mcpPort,
    hubUrl,
    lanUrls,
  });

  const asset = resolveReleaseAsset(installOs, version, winPkgKind, linuxPkgKind);
  const releasesTagUrl = getReleaseTagUrl(version);

  const codeCommandTitle =
    installOs === "linux"
      ? linuxPkgKind === "headless"
        ? "Linux Headless 一键接入命令"
        : "Linux 桌面端节点配对命令（解压后执行）"
      : installOs === "windows"
        ? nodeDistDisabled || relayTunnelActive
          ? "Windows 节点配对命令（安装 setup 后执行）"
          : "PowerShell 命令"
        : nodeDistDisabled || relayTunnelActive
          ? "macOS 节点配对命令（安装桌面版后执行）"
          : "终端命令";

  const codeCommandText = (() => {
    const code = pairData?.code || "";
    if (!code) return "";
    if (installOs === "linux") {
      return linuxPkgKind === "headless"
        ? buildLinuxHeadlessCommand({ version, pairCode: code })
        : buildDesktopNodeCommand({ os: "linux", pairCode: code });
    }
    if (nodeDistDisabled || relayTunnelActive) {
      return buildDesktopNodeCommand({ os: installOs, pairCode: code });
    }
    return installOs === "windows"
      ? pairData?.installWin || buildDesktopNodeCommand({ os: "windows", pairCode: code })
      : pairData?.installUnix || buildDesktopNodeCommand({ os: "macos", pairCode: code });
  })();

  const lanCommandTitle =
    installOs === "linux"
      ? linuxPkgKind === "headless"
        ? "Linux Headless 局域网一键接入"
        : "Linux 桌面端局域网命令（解压后执行）"
      : installOs === "windows"
        ? "PowerShell 局域网命令"
        : "终端局域网命令";

  const lanCommandText =
    installOs === "linux"
      ? linuxPkgKind === "headless"
        ? buildLinuxHeadlessCommand({ version, lanHubUrl: lanCmdBaseUrl })
        : buildDesktopNodeCommand({ os: "linux", lanHubUrl: lanCmdBaseUrl })
      : installOs === "windows"
        ? `irm "${lanCmdBaseUrl}/node/install.ps1" | iex`
        : `curl -fsSL "${lanCmdBaseUrl}/node/install.sh" | sh`;

  const handleDownloadAsset = async (withPairCode: boolean) => {
    if (!isExternalWebUrl(asset.downloadUrl)) {
      toast("GitHub 下载地址无效", "error");
      return;
    }
    let copiedCode = false;
    if (withPairCode && pairData?.code && navigator.clipboard) {
      try {
        await navigator.clipboard.writeText(pairData.code);
        copiedCode = true;
      } catch {
        copiedCode = false;
      }
    }
    const opened = await openExternalUrl(asset.downloadUrl);
    if (!opened) {
      toast("未能拉起系统浏览器，请先复制 GitHub 直链手动打开", "error");
      return;
    }
    if (withPairCode && pairData?.code) {
      if (copiedCode) {
        toast(`已复制配对码并开始下载 ${asset.fileName}`, "success");
      } else {
        toast("已打开 GitHub 直链，请手动复制下方配对码", "info");
      }
    } else {
      toast(`已开始下载 ${asset.fileName}`, "success");
    }
  };

  const renderDownloadCard = (withPairCode: boolean) => (
    <div className="nx-dl-card">
      <div className="nx-row-between" style={{ gap: 8 }}>
        <div className="nx-row" style={{ gap: 8 }}>
          <span className="nx-strong" style={{ fontSize: 13 }}>
            {installOs === "linux" && linuxPkgKind === "headless" ? "Headless 客户端" : "客户端安装包"}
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
          <span className="nx-muted" style={{ fontSize: 12 }}>
            {asset.kindLabel}
          </span>
        )}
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
            disabled={withPairCode && pairLoading}
            onClick={() => void handleDownloadAsset(withPairCode)}
          >
            <IconDownload size={14} />
            {withPairCode ? "复制配对码并下载" : "GitHub 直链下载"}
          </Button>
        </div>
      </div>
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

      <TabStage activeKey={effectiveTab} order={PAIR_TAB_ORDER} className="nx-stack">
        {effectiveTab === "code" ? (
          <>
            {nodeDistDisabled && (
              <span className="nx-muted" style={{ fontSize: 12 }}>
                桌面端登录后会自动接入当前电脑，此处用于接入其他远程或 Linux Headless 服务器
              </span>
            )}
            {relayTunnelActive && !nodeDistDisabled && (
              <span className="nx-muted" style={{ fontSize: 12 }}>
                云端服务仅转发 AI 流量，添加设备将通过本机局域网地址配对接入
              </span>
            )}

            <div className="nx-field">
              <label className="nx-field-label" htmlFor="pair-label-input">
                设备名称
              </label>
              <div className="nx-row" style={{ flexWrap: "nowrap" }}>
                <div className="nx-flex-1">
                  <TextInput
                    id="pair-label-input"
                    autoFocus
                    size="sm"
                    value={pairLabel}
                    onChange={setPairLabel}
                    placeholder="可选"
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
                  title="重新签发配对码"
                  onClick={() => void issuePairCode(pairLabel)}
                >
                  <IconRefresh size={14} className={pairLoading ? "is-spinning" : ""} />
                  换码
                </Button>
              </div>
            </div>

            {renderDownloadCard(true)}

            <div className="nx-field">
              <div className="nx-row-between">
                <span className="nx-field-label">{codeCommandTitle}</span>
                <CopyButton size="xs" variant="tonal" label="复制" text={codeCommandText} />
              </div>
              <pre
                key={`${installOs}-${linuxPkgKind}-${nodeDistDisabled ? "nodist" : "dist"}-${relayTunnelActive ? "relay" : "direct"}`}
                className="st-code-block nx-fade-in"
                style={{ border: 0, background: "var(--nx-surface2)" }}
              >
                {pairLoading ? "正在生成…" : codeCommandText || "-"}
              </pre>
            </div>

            <div className="nx-field">
              <div className="nx-row-between">
                <span className="nx-field-label">一次性配对码（10 分钟有效）</span>
                <CopyButton size="xs" variant="tonal" label="复制" text={pairData?.code ?? ""} />
              </div>
              <div className="nx-dl-code-full">
                {pairLoading ? "正在签发…" : pairData?.code || "-"}
              </div>
            </div>
          </>
        ) : (
          <>
            {renderDownloadCard(false)}

            <div className="nx-field">
              <div className="nx-row-between">
                <span className="nx-field-label">{lanCommandTitle}</span>
                <CopyButton size="xs" variant="tonal" label="复制" text={lanCommandText} />
              </div>
              <pre
                key={`${installOs}-${linuxPkgKind}`}
                className="st-code-block nx-fade-in"
                style={{ border: 0, background: "var(--nx-surface2)" }}
              >
                {lanCommandText}
              </pre>
            </div>
          </>
        )}
      </TabStage>
    </Modal>
  );
}
