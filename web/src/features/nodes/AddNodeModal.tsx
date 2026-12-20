import { useCallback, useEffect, useRef, useState } from "react";
import { apiPost } from "../../lib/api";
import type { PairCodePayload } from "../../lib/api";
import { openExternalUrl } from "../../lib/tauriDesktop";
import { isExternalWebUrl } from "../workspace/workspaceUtils";
import { IconRefresh } from "../../components/Icons";
import {
  Badge,
  Button,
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

export function detectClientArch(): InstallArch {
  if (typeof navigator === "undefined") return "x86_64";
  const ua = navigator.userAgent;
  if (/ARM64|aarch64|Apple/i.test(ua) && /Mac|ARM64|aarch64/i.test(ua)) {
    return /Mac/i.test(ua) && !/Intel/i.test(ua)
      ? "aarch64"
      : /ARM64|aarch64/i.test(ua)
        ? "aarch64"
        : "x86_64";
  }
  return "x86_64";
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
  onClose: () => void;
}

export function AddNodeModal({
  open,
  mcpPort,
  hubUrl,
  lanUrls,
  onClose,
}: AddNodeModalProps) {
  const toast = useToast();
  const [pairTab, setPairTab] = useState<PairTab>("code");
  const [installOs, setInstallOs] = useState<InstallOs>(detectClientOs);
  const [installArch, setInstallArch] = useState<InstallArch>(detectClientArch);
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

  return (
    <Modal open={open} width={560} title="添加设备节点" onClose={onClose}>
      <div className="nx-row-between">
        <Segmented
          size="sm"
          value={pairTab}
          onChange={setPairTab}
          options={[
            { value: "code", label: "跨网配对接入" },
            { value: "lan", label: "局域网免码接入" },
          ]}
        />
        <Segmented
          size="sm"
          value={installOs}
          onChange={(os) => {
            setInstallOs(os);
            if (os === "macos") setInstallArch("aarch64");
            else if (os === "windows") setInstallArch("x86_64");
          }}
          options={[
            { value: "windows", label: "Windows" },
            { value: "macos", label: "macOS" },
            { value: "linux", label: "Linux" },
          ]}
        />
      </div>

      <TabStage activeKey={pairTab} order={PAIR_TAB_ORDER} className="nx-stack">
        {pairTab === "code" ? (
          <>
            <div className="nx-field">
              <label className="nx-field-label" htmlFor="pair-label-input">
                预设设备备注名（可选）
              </label>
              <div className="nx-row" style={{ flexWrap: "nowrap" }}>
                <div className="nx-flex-1">
                  <TextInput
                    id="pair-label-input"
                    autoFocus
                    size="sm"
                    value={pairLabel}
                    onChange={setPairLabel}
                    placeholder="例如：书房台式机 / MacBook Pro"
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
                  title="重新签发一次性配对码"
                  onClick={() => void issuePairCode(pairLabel)}
                >
                  <IconRefresh size={14} className={pairLoading ? "is-spinning" : ""} />
                  换码
                </Button>
              </div>
            </div>

            <div className="nx-field">
              <div className="nx-row-between">
                <div className="nx-row" style={{ gap: 6 }}>
                  <span className="nx-field-label">
                    {installOs === "windows" ? "PowerShell 一行安装命令" : "终端一行安装命令"}
                  </span>
                  <Badge tone="success">推荐</Badge>
                </div>
                <CopyButton
                  size="xs"
                  variant="tonal"
                  label="复制命令"
                  text={
                    installOs === "windows"
                      ? pairData?.installWin || ""
                      : pairData?.installUnix || ""
                  }
                />
              </div>
              <pre
                key={installOs}
                className="st-code-block nx-fade-in"
                style={{ border: 0, background: "var(--nx-surface2)" }}
              >
                {pairLoading
                  ? "正在生成安装命令…"
                  : installOs === "windows"
                    ? pairData?.installWin || "-"
                    : pairData?.installUnix || "-"}
              </pre>
              <p className="st-dlg-tip">
                自动拉取客户端（SHA-256 校验）、兑换配对凭证并注册开机静默自启。
              </p>
            </div>

            <div className="st-dlg-divider-list">
              <SettingRow
                title="免命令行双击运行"
                desc="自动复制配对码并下载单文件客户端，双击即可自动识码常驻"
              >
                <Segmented
                  size="sm"
                  value={installArch}
                  onChange={setInstallArch}
                  options={[
                    { value: "x86_64", label: "x64" },
                    { value: "aarch64", label: "ARM64" },
                  ]}
                />
                {installArch === "aarch64" ? (
                  <Button size="sm" variant="standard" disabled>
                    暂不支持当前架构
                  </Button>
                ) : (
                  pairData?.downloadUrl && (
                    <Button
                      size="sm"
                      variant="primary"
                      onClick={() => {
                        void (async () => {
                          if (!isExternalWebUrl(pairData.downloadUrl)) {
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
                          const sep = pairData.downloadUrl.includes("?") ? "&" : "?";
                          const opened = await openExternalUrl(
                            `${pairData.downloadUrl}${sep}os=${installOs}&arch=${installArch}`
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
                  )
                )}
              </SettingRow>

              <SettingRow title="已有客户端？" desc={`一次性配对码：${maskedPairCode}`}>
                <CopyButton size="xs" text={pairData?.code ?? ""} label="仅复制配对码" />
              </SettingRow>
            </div>
          </>
        ) : (
          <>
            <div className="nx-field">
              <div className="nx-row-between">
                <span className="nx-field-label">
                  {installOs === "windows" ? "PowerShell 局域网免码安装" : "终端局域网免码安装"}
                </span>
                <CopyButton
                  size="xs"
                  variant="tonal"
                  label="复制命令"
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
              <p className="st-dlg-tip">
                在同局域网电脑执行后自动发现主控并敲门，随后在本页顶部点击「允许接入」即可。
              </p>
            </div>

            <div className="st-dlg-divider-list">
              <SettingRow
                title="免命令行双击运行"
                desc="下载单文件客户端放到局域网电脑双击，经 UDP 广播毫秒级自动发现主控"
              >
                <Segmented
                  size="sm"
                  value={installArch}
                  onChange={setInstallArch}
                  options={[
                    { value: "x86_64", label: "x64" },
                    { value: "aarch64", label: "ARM64" },
                  ]}
                />
                {installArch === "aarch64" ? (
                  <Button size="sm" variant="standard" disabled>
                    暂不支持当前架构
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
                    下载客户端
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
