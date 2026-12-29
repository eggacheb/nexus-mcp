import { useCallback, useEffect, useRef, useState } from "react";
import { apiPost } from "../../lib/api";
import type { PairCodePayload } from "../../lib/api";
import { openExternalUrl } from "../../lib/tauriDesktop";
import { isExternalWebUrl } from "../workspace/workspaceUtils";
import { IconRefresh } from "../../components/Icons";
import {
  Button,
  CodeTag,
  CopyButton,
  Modal,
  Segmented,
  SettingRow,
  TabStage,
  TextInput,
  useToast,
} from "../../components/ui";

export type PairTab = "code" | "lan";
export type InstallOs = "windows" | "macos" | "linux";
export type InstallArch = "x86_64" | "aarch64";

const PAIR_TAB_ORDER: readonly PairTab[] = ["code", "lan"];
const GITHUB_RELEASES_URL =
  "https:" + "//github.com/eggacheb/nexus-mcp/releases/latest";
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

export function defaultArchForOs(os: InstallOs): InstallArch {
  return os === "macos" ? "aarch64" : "x86_64";
}

export function isSupportedInstallTarget(os: InstallOs, arch: InstallArch): boolean {
  if (os === "macos") return arch === "aarch64";
  return arch === "x86_64";
}

export function detectClientOs(): InstallOs {
  if (typeof navigator === "undefined") return "windows";
  const ua = navigator.userAgent;
  if (/Mac/i.test(ua)) return "macos";
  if (/Linux/i.test(ua) && !/Android/i.test(ua)) return "linux";
  return "windows";
}

export function detectClientArch(os: InstallOs = detectClientOs()): InstallArch {
  // 按 ADR-0014：macOS 官方仅预编译 Apple Silicon (arm64)，且现代 macOS 浏览器已冻结 UA 为 "Intel Mac OS X"；
  // Windows 与 Linux 官方预编译为 x64，初始均默认落在对应平台的官方支持架构上。
  return defaultArchForOs(os);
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
  const browserIsLan =
    Boolean(browserHost) &&
    browserHost !== "localhost" &&
    browserHost !== "127.0.0.1" &&
    browserHost !== "::1" &&
    browserHost !== "[::1]";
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
  mcpPort: number;
  hubUrl: string;
  lanUrls: string[];
  nodeDistDisabled?: boolean;
  onClose: () => void;
}

export function AddNodeModal({
  open,
  mcpPort,
  hubUrl,
  lanUrls,
  nodeDistDisabled = false,
  onClose,
}: AddNodeModalProps) {
  const toast = useToast();
  const [pairTab, setPairTab] = useState<PairTab>("code");
  const [installOs, setInstallOs] = useState<InstallOs>(detectClientOs);
  const [installArch, setInstallArch] = useState<InstallArch>(() =>
    detectClientArch(detectClientOs())
  );
  const [pairLabel, setPairLabel] = useState("");
  const [pairData, setPairData] = useState<PairCodePayload | null>(null);
  const [pairLoading, setPairLoading] = useState(false);
  const lastIssuedLabelRef = useRef<string>("");
  const wasOpenRef = useRef(false);

  const issuePairCode = useCallback(
    async (customLabel?: string) => {
      const normalized = customLabel?.trim() || "";
      lastIssuedLabelRef.current = normalized;
      setPairLoading(true);
      try {
        const res = await apiPost<PairCodePayload>("/api/nodes/pair-code", {
          label: normalized || undefined,
        });
        setPairData(res);
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setPairLoading(false);
      }
    },
    [toast]
  );

  useEffect(() => {
    if (open && !wasOpenRef.current) {
      setPairTab("code");
      setPairLabel("");
      lastIssuedLabelRef.current = "";
      void issuePairCode("");
    }
    wasOpenRef.current = open;
  }, [open, issuePairCode]);

  useEffect(() => {
    if (!open || pairTab !== "code") return;
    const normalized = pairLabel.trim();
    if (normalized === lastIssuedLabelRef.current) return;
    const timer = window.setTimeout(() => {
      void issuePairCode(normalized);
    }, 350);
    return () => window.clearTimeout(timer);
  }, [open, pairTab, pairLabel, issuePairCode]);

  const { lanCmdBaseUrl, lanDownloadBaseUrl } = resolveLanEndpoints({
    mcpPort,
    hubUrl,
    lanUrls,
  });

  const maskedPairCode = pairData?.code
    ? pairData.code.length > 18
      ? `${pairData.code.slice(0, 10)}…${pairData.code.slice(-6)}`
      : pairData.code
    : "正在签发…";

  const archSupported = isSupportedInstallTarget(installOs, installArch);
  const effectiveTab: PairTab = nodeDistDisabled ? "code" : pairTab;
  const headlessCmd =
    installOs === "windows" ? pairData?.commandWin || "" : pairData?.commandUnix || "";

  return (
    <Modal open={open} width={520} title="添加设备" onClose={onClose}>
      <div className="nx-row-between">
        {nodeDistDisabled ? (
          <Button
            size="sm"
            variant="tonal"
            onClick={() => {
              void openExternalUrl(GITHUB_RELEASES_URL).then((ok) => {
                if (!ok) toast("未能拉起系统浏览器，请手动访问 GitHub Releases", "error");
              });
            }}
          >
            GitHub Releases 下载客户端
          </Button>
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
          onChange={(os) => {
            setInstallOs(os);
            setInstallArch(defaultArchForOs(os));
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
                桌面端远程模式开启「本机作为工作节点接入」会自动配对，下方命令仅用于无头节点接入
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

            <div className="nx-field">
              <div className="nx-row-between">
                <span className="nx-field-label">
                  {nodeDistDisabled
                    ? installOs === "windows"
                      ? "无头节点命令（Windows）"
                      : "无头节点命令（macOS / Linux）"
                    : installOs === "windows"
                      ? "PowerShell 命令"
                      : "终端命令"}
                </span>
                <CopyButton
                  size="xs"
                  variant="tonal"
                  label="复制"
                  text={
                    nodeDistDisabled
                      ? headlessCmd
                      : installOs === "windows"
                        ? pairData?.installWin || ""
                        : pairData?.installUnix || ""
                  }
                />
              </div>
              <pre
                key={`${installOs}-${nodeDistDisabled ? "nodist" : "dist"}`}
                className="st-code-block nx-fade-in"
                style={{ border: 0, background: "var(--nx-surface2)" }}
              >
                {pairLoading
                  ? "正在生成…"
                  : nodeDistDisabled
                    ? headlessCmd || "-"
                    : installOs === "windows"
                      ? pairData?.installWin || "-"
                      : pairData?.installUnix || "-"}
              </pre>
            </div>

            <div className="st-dlg-divider-list">
              {!nodeDistDisabled && (
                <SettingRow title="单文件客户端">
                  <Segmented
                    size="sm"
                    value={installArch}
                    onChange={setInstallArch}
                    options={[
                      { value: "x86_64", label: "x64" },
                      { value: "aarch64", label: "ARM64" },
                    ]}
                  />
                  {!archSupported ? (
                    <Button size="sm" variant="standard" disabled>
                      暂不支持
                    </Button>
                  ) : !pairData?.downloadUrl || pairLoading ? (
                    <Button size="sm" variant="primary" disabled>
                      复制并下载
                    </Button>
                  ) : (
                    <Button
                      size="sm"
                      variant="primary"
                      onClick={() => {
                        void (async () => {
                          const downloadUrl = pairData.downloadUrl;
                          if (!downloadUrl || !isExternalWebUrl(downloadUrl)) {
                            toast("客户端下载地址无效", "error");
                            return;
                          }
                          let copiedCode = true;
                          if (pairData.code && navigator.clipboard) {
                            try {
                              await navigator.clipboard.writeText(pairData.code);
                            } catch {
                              copiedCode = false;
                            }
                          }
                          const sep = downloadUrl.includes("?") ? "&" : "?";
                          const opened = await openExternalUrl(
                            `${downloadUrl}${sep}os=${installOs}&arch=${installArch}`
                          );
                          if (opened && copiedCode) {
                            toast("已复制配对码并开始下载客户端", "success");
                          } else if (opened) {
                            toast("已打开下载链接，但自动复制配对码失败，请手动复制", "error");
                          } else {
                            toast("未能拉起系统浏览器下载客户端，请检查默认浏览器设置", "error");
                          }
                        })();
                      }}
                    >
                      复制并下载
                    </Button>
                  )}
                </SettingRow>
              )}

              <SettingRow title="配对码">
                <CodeTag>{maskedPairCode}</CodeTag>
                <CopyButton size="xs" text={pairData?.code ?? ""} label="复制" />
              </SettingRow>
            </div>
          </>
        ) : (
          <>
            <div className="nx-field">
              <div className="nx-row-between">
                <span className="nx-field-label">
                  {installOs === "windows" ? "PowerShell 命令" : "终端命令"}
                </span>
                <CopyButton
                  size="xs"
                  variant="tonal"
                  label="复制"
                  text={
                    installOs === "windows"
                      ? `irm "${lanCmdBaseUrl}/node/install.ps1" | iex`
                      : `curl -fsSL "${lanCmdBaseUrl}/node/install.sh" | sh`
                  }
                />
              </div>
              <pre
                key={installOs}
                className="st-code-block nx-fade-in"
                style={{ border: 0, background: "var(--nx-surface2)" }}
              >
                {installOs === "windows"
                  ? `irm "${lanCmdBaseUrl}/node/install.ps1" | iex`
                  : `curl -fsSL "${lanCmdBaseUrl}/node/install.sh" | sh`}
              </pre>
            </div>

            <div className="st-dlg-divider-list">
              <SettingRow title="单文件客户端">
                <Segmented
                  size="sm"
                  value={installArch}
                  onChange={setInstallArch}
                  options={[
                    { value: "x86_64", label: "x64" },
                    { value: "aarch64", label: "ARM64" },
                  ]}
                />
                {!archSupported ? (
                  <Button size="sm" variant="standard" disabled>
                    暂不支持
                  </Button>
                ) : (
                  <Button
                    size="sm"
                    variant="primary"
                    onClick={() => {
                      void (async () => {
                        if (!isExternalWebUrl(lanDownloadBaseUrl)) {
                          toast("局域网下载地址无效", "error");
                          return;
                        }
                        const opened = await openExternalUrl(
                          `${lanDownloadBaseUrl}/node/bin?os=${installOs}&arch=${installArch}`
                        );
                        if (!opened) {
                          toast("未能拉起系统浏览器下载客户端，请检查默认浏览器设置", "error");
                        }
                      })();
                    }}
                  >
                    下载
                  </Button>
                )}
              </SettingRow>
            </div>
          </>
        )}
      </TabStage>
    </Modal>
  );
}
