import { useState } from "react";
import { createPortal } from "react-dom";
import { apiGet, apiPost, type StatusPayload } from "../lib/api";
import {
  DEFAULT_CONNECTOR_MENTION,
  loadConnectorMention,
  normalizeConnectorMention,
  saveConnectorMention,
} from "../lib/connectorMention.mjs";
import {
  openBrowserExtensionSettings,
  openExternalUrl,
  type BrowserExtensionSettingsTarget,
} from "../lib/tauriDesktop";
import { writeClipboardText } from "../features/workspace/workspaceUtils";
import {
  UserscriptPreviewCard,
  type UserscriptBrowserKind,
  type UserscriptPreviewTab,
} from "../features/userscript/UserscriptPreviewCard";
import {
  IconCheck,
  IconCopy,
  IconExternalLink,
  IconShieldAlert,
} from "../components/Icons";
import {
  Badge,
  Button,
  Card,
  CardHead,
  CodeTag,
  PageHead,
  Segmented,
  StatusIndicator,
  TextInput,
  useToast,
} from "../components/ui";

const HTTPS_PROTO = "https:" + "//";

const BROWSER_OPTIONS: { value: UserscriptBrowserKind; label: string }[] = [
  { value: "chrome", label: "Chrome" },
  { value: "edge", label: "Edge" },
];

const BROWSER_META: Record<
  UserscriptBrowserKind,
  {
    name: string;
    storeLabel: string;
    storeUrl: string;
    settingsTarget: BrowserExtensionSettingsTarget;
    extDetailUrl: string;
  }
> = {
  chrome: {
    name: "Chrome",
    storeLabel: "前往 Chrome 商店",
    storeUrl: `${HTTPS_PROTO}chromewebstore.google.com/detail/tampermonkey/dhdgffkkebhmkfjojejmpbldmpobfkfo`,
    settingsTarget: "chrome-tampermonkey",
    extDetailUrl: "chrome://extensions/?id=dhdgffkkebhmkfjojejmpbldmpobfkfo",
  },
  edge: {
    name: "Edge",
    storeLabel: "前往 Edge 商店",
    storeUrl: `${HTTPS_PROTO}microsoftedge.microsoft.com/addons/detail/tampermonkey/iikmkjmpaadaobahmlepeloendndfphd`,
    settingsTarget: "edge-tampermonkey",
    extDetailUrl: "edge://extensions/?id=iikmkjmpaadaobahmlepeloendndfphd",
  },
};

interface UserscriptTicketResponse {
  ok?: boolean;
  installUrl: string;
  filename: string;
  mention: string;
  expiresInSec: number;
}

interface UserscriptSourceResponse {
  filename: string;
  mention: string;
  content: string;
}

export function UserscriptPage({
  active = true,
  status,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  status: StatusPayload | null;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const remoteAdminMode = Boolean(status?.remoteAdminMode);
  const [browser, setBrowser] = useState<UserscriptBrowserKind>("chrome");
  const [previewTab, setPreviewTab] = useState<UserscriptPreviewTab>("widget");
  const [mentionInput, setMentionInput] = useState<string>(() => {
    const saved = loadConnectorMention();
    return saved === DEFAULT_CONNECTOR_MENTION ? "" : saved;
  });
  const [installing, setInstalling] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [openingSettings, setOpeningSettings] =
    useState<BrowserExtensionSettingsTarget | null>(null);

  const effectiveMention = normalizeConnectorMention(mentionInput);
  const isCustomMention = effectiveMention !== DEFAULT_CONNECTOR_MENTION;
  const currentBrowser = BROWSER_META[browser];

  const handleMentionChange = (val: string) => {
    setMentionInput(val);
    saveConnectorMention(undefined, val);
  };

  const handleResetMention = () => {
    setMentionInput("");
    saveConnectorMention(undefined, "");
    toast(`已恢复默认连接器名称 ${DEFAULT_CONNECTOR_MENTION}`, "success");
  };

  const handleCopyText = async (text: string, label: string) => {
    const ok = await writeClipboardText(text);
    toast(ok ? `已复制${label}` : `复制${label}失败`, ok ? "success" : "error");
  };

  const handleOpenStore = async () => {
    const ok = await openExternalUrl(currentBrowser.storeUrl);
    if (ok) {
      toast(`已打开 ${currentBrowser.name} 油猴商店`, "success");
    } else {
      const copied = await writeClipboardText(currentBrowser.storeUrl);
      toast(
        copied
          ? `未能拉起浏览器，已复制 ${currentBrowser.name} 商店链接`
          : `未能打开 ${currentBrowser.name} 商店页面，请手动访问`,
        "error"
      );
    }
  };

  const handleOpenExtensionSettings = async () => {
    const target = currentBrowser.settingsTarget;
    setOpeningSettings(target);
    try {
      const res = await openBrowserExtensionSettings(target);
      if (res.opened) {
        toast(
          `已在 ${res.browserName} 打开油猴详情页，请开启「允许运行用户脚本」`,
          "success"
        );
      } else {
        const copied = await writeClipboardText(res.url);
        toast(
          copied
            ? `未自动拉起 ${res.browserName}，已复制 ${res.url}，请粘贴到地址栏打开`
            : `请手动在 ${res.browserName} 地址栏打开 ${res.url}`,
          "info"
        );
      }
    } finally {
      setOpeningSettings(null);
    }
  };

  const handleOneClickInstall = async () => {
    if (remoteAdminMode) {
      toast("远程管理模式不支持本机一键安装，请点击右上角「导出脚本」", "info");
      return;
    }
    setInstalling(true);
    try {
      const res = await apiPost<UserscriptTicketResponse>("/api/userscript/ticket", {
        mention: effectiveMention,
      });
      const opened = await openExternalUrl(res.installUrl);
      if (opened) {
        toast(
          `已在浏览器打开安装页（默认注入 ${res.mention}），请在油猴页面点确认`,
          "success"
        );
      } else {
        const copied = await writeClipboardText(res.installUrl);
        toast(
          copied
            ? "未能自动拉起浏览器，已复制本机脚本安装链接（2 分钟有效）"
            : "未能打开浏览器，请改用「导出脚本」手动导入",
          "error"
        );
      }
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setInstalling(false);
    }
  };

  const handleExportScript = async (copyOnly: boolean) => {
    setExporting(true);
    try {
      const res = await apiGet<UserscriptSourceResponse>(
        `/api/userscript/source?mention=${encodeURIComponent(effectiveMention)}`
      );
      if (copyOnly) {
        const ok = await writeClipboardText(res.content);
        toast(
          ok
            ? `已复制油猴脚本源码（默认注入 ${res.mention}）`
            : "复制脚本源码失败，请重试",
          ok ? "success" : "error"
        );
        return;
      }
      const blob = new Blob([res.content], {
        type: "text/javascript;charset=utf-8",
      });
      const blobUrl = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = blobUrl;
      link.download = res.filename || "nexus-mcp-gemini.js";
      document.body.appendChild(link);
      link.click();
      document.body.removeChild(link);
      window.setTimeout(() => URL.revokeObjectURL(blobUrl), 2000);
      toast(`已导出 ${res.filename}（默认注入 ${res.mention}）`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setExporting(false);
    }
  };

  const headMetaContent = (
    <StatusIndicator tone="success" label={`自动前置 ${effectiveMention}`} />
  );

  const headActionsContent = (
    <>
      <Button
        variant="ghost"
        disabled={exporting}
        onClick={() => void handleExportScript(true)}
      >
        <IconCopy size={14} />
        复制源码
      </Button>
      <Button
        disabled={exporting}
        onClick={() => void handleExportScript(false)}
      >
        导出脚本
      </Button>
    </>
  );

  const useExternalHead =
    headMetaSlot !== undefined || headActionsSlot !== undefined;

  return (
    <div
      className={useExternalHead ? "st-stage-body" : "st-page-container"}
      style={!useExternalHead && !active ? { display: "none" } : undefined}
    >
      {active &&
        headMetaSlot &&
        createPortal(
          <div className="nx-row nx-fade-in">{headMetaContent}</div>,
          headMetaSlot
        )}
      {active &&
        headActionsSlot &&
        createPortal(
          <div className="nx-row nx-fade-in">{headActionsContent}</div>,
          headActionsSlot
        )}

      {!useExternalHead && (
        <PageHead meta={headMetaContent} actions={headActionsContent} />
      )}

      <div className="us-grid">
        {/* 左侧主栏：连接器配置 + 纵向轨道三步向导 */}
        <div className="us-col">
          <Card tile>
            <CardHead
              title="连接器自动注入"
              meta="发消息时自动前置 @连接器名称，并与「新建会话」页同步"
              trailing={
                <div className="nx-row">
                  {isCustomMention && (
                    <Button size="xs" variant="ghost" onClick={handleResetMention}>
                      恢复默认
                    </Button>
                  )}
                  <Badge tone="brand">v1.8.3</Badge>
                </div>
              }
            />

            <div className="us-mention-bar">
              <div className="us-mention-bar__input">
                <TextInput
                  size="md"
                  value={mentionInput}
                  onChange={handleMentionChange}
                  placeholder={`输入自定义连接器名称，留空默认 ${DEFAULT_CONNECTOR_MENTION}`}
                />
              </div>
              <div className="us-mention-pill" title="写入脚本的默认连接器前缀">
                <span className="us-mention-pill__label">生效前缀</span>
                <CodeTag>{effectiveMention}</CodeTag>
              </div>
            </div>

            <p className="us-mention-note">
              安装后也可在 Gemini 悬浮卡里随时修改名称，或切换「每会话首条 / 每条消息」。
            </p>
          </Card>

          <Card className="us-steps-card">
            <CardHead
              title="安装与首次配置"
              meta="选择你的浏览器，按 1 → 2 → 3 完成配置"
              trailing={
                <Segmented
                  size="sm"
                  value={browser}
                  options={BROWSER_OPTIONS}
                  onChange={(v) => setBrowser(v)}
                />
              }
            />

            <ol className="us-stepper">
              <li className="us-stepper__item">
                <div className="us-stepper__rail" aria-hidden="true">
                  <span className="us-stepper__num">1</span>
                  <span className="us-stepper__line" />
                </div>
                <div className="us-stepper__content">
                  <div className="us-stepper__row">
                    <div className="us-stepper__heading">
                      <h3 className="us-stepper__title">安装 Tampermonkey 扩展</h3>
                      <p className="us-stepper__desc">
                        尚未安装油猴时前往商店添加；已安装直接看第 2 步。
                      </p>
                    </div>
                    <div className="us-stepper__act">
                      <Button size="xs" onClick={() => void handleOpenStore()}>
                        <IconExternalLink size={13} />
                        {currentBrowser.storeLabel}
                      </Button>
                    </div>
                  </div>
                </div>
              </li>

              <li className="us-stepper__item">
                <div className="us-stepper__rail" aria-hidden="true">
                  <span className="us-stepper__num is-warn">2</span>
                  <span className="us-stepper__line" />
                </div>
                <div className="us-stepper__content">
                  <div className="us-stepper__row">
                    <div className="us-stepper__heading">
                      <div className="us-stepper__title-line">
                        <h3 className="us-stepper__title">开启「允许运行用户脚本」</h3>
                        <Badge tone="warning">首次必做</Badge>
                      </div>
                      <p className="us-stepper__desc">
                        打开 {currentBrowser.name} 油猴扩展详情页勾选该项并重启浏览器。
                      </p>
                    </div>
                    <div className="us-stepper__act">
                      <Button
                        size="xs"
                        variant="tonal"
                        disabled={openingSettings !== null}
                        onClick={() => void handleOpenExtensionSettings()}
                      >
                        打开油猴设置
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        title={`复制 ${currentBrowser.extDetailUrl}`}
                        onClick={() =>
                          void handleCopyText(
                            currentBrowser.extDetailUrl,
                            `${currentBrowser.name} 油猴设置页地址`
                          )
                        }
                      >
                        <IconCopy size={13} />
                        复制地址
                      </Button>
                    </div>
                  </div>

                  {/* 单层扁平警示块：无框套框、无重复文案，可一键联动右侧开关示意图 */}
                  <div className="us-notice">
                    <div className="us-notice__top">
                      <span className="us-notice__label">
                        <IconShieldAlert size={14} />
                        认准下方提示对应的开关（开启后重启生效）
                      </span>
                      <button
                        type="button"
                        className={`us-notice__link ${previewTab === "permission" ? "is-active" : ""}`.trim()}
                        onClick={() => setPreviewTab("permission")}
                      >
                        {previewTab === "permission"
                          ? "✓ 右侧已切至开关图"
                          : "对照右侧开关图 →"}
                      </button>
                    </div>

                    <p className="us-notice__quote">
                      此扩展程序将能够运行未经 Google
                      审核的代码。这可能不安全，仅在您清楚了解相关风险并确认操作安全的情况下，才应启用此功能。
                    </p>

                    <div className="us-notice__meta">
                      <span className="us-notice__meta-item is-ok">
                        <IconCheck size={12} />
                        无需开启「允许访问文件网址」
                      </span>
                      {browser === "chrome" && (
                        <span className="us-notice__meta-item">
                          <i className="us-notice__dot" />
                          旧版 Chrome（&lt; 138）改开扩展页「开发者模式」
                        </span>
                      )}
                    </div>
                  </div>
                </div>
              </li>

              <li className="us-stepper__item is-last">
                <div className="us-stepper__rail" aria-hidden="true">
                  <span className="us-stepper__num is-primary">3</span>
                </div>
                <div className="us-stepper__content">
                  <div className="us-stepper__row">
                    <div className="us-stepper__heading">
                      <h3 className="us-stepper__title">一键安装或覆盖更新脚本</h3>
                      <p className="us-stepper__desc">
                        {remoteAdminMode
                          ? "远程模式请点右上角「导出脚本」或「复制源码」在油猴面板手动导入。"
                          : "自动唤起油猴确认页完成安装，刷新（F5）Gemini 页面即刻生效。"}
                      </p>
                    </div>
                    <div className="us-stepper__act">
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={installing || remoteAdminMode}
                        onClick={() => void handleOneClickInstall()}
                      >
                        <IconExternalLink size={14} />
                        {installing ? "生成链接…" : "一键安装脚本"}
                      </Button>
                    </div>
                  </div>
                </div>
              </li>
            </ol>
          </Card>
        </div>

        {/* 右侧栏：高保真仿真浏览器效果图，与左栏等高齐平并联动浏览器选择 */}
        <div className="us-col us-col--preview">
          <UserscriptPreviewCard
            effectiveMention={effectiveMention}
            previewTab={previewTab}
            onPreviewTabChange={setPreviewTab}
            browser={browser}
          />
        </div>
      </div>
    </div>
  );
}
