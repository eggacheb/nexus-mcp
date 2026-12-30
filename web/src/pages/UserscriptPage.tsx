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
  isTauriDesktop,
  openBrowserExtensionSettings,
  openExternalUrl,
  stageDesktopUserscriptInstall,
  type BrowserExtensionSettingsTarget,
} from "../lib/tauriDesktop";
import { writeClipboardText } from "../features/workspace/workspaceUtils";
import {
  UserscriptPreviewCard,
  type UserscriptBrowserKind,
  type UserscriptPreviewTab,
} from "../features/userscript/UserscriptPreviewCard";
import {
  IconChevronDown,
  IconCopy,
  IconGlobe,
  IconPlug,
  IconShield,
} from "../components/Icons";
import { Button, Collapse, PageHead, useToast } from "../components/ui";

const HTTPS_PROTO = "https:" + "//";

const BROWSER_META: Record<
  UserscriptBrowserKind,
  {
    name: string;
    storeUrl: string;
    settingsTarget: BrowserExtensionSettingsTarget;
    extDetailUrl: string;
  }
> = {
  chrome: {
    name: "Chrome",
    storeUrl: `${HTTPS_PROTO}chromewebstore.google.com/detail/tampermonkey/dhdgffkkebhmkfjojejmpbldmpobfkfo`,
    settingsTarget: "chrome-tampermonkey",
    extDetailUrl: "chrome://extensions/?id=dhdgffkkebhmkfjojejmpbldmpobfkfo",
  },
  edge: {
    name: "Edge",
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
  const inDesktop = isTauriDesktop();
  const canOneClickInstall = !remoteAdminMode || inDesktop;
  const [browser, setBrowser] = useState<UserscriptBrowserKind>("chrome");
  const [previewTab, setPreviewTab] = useState<UserscriptPreviewTab>("widget");
  const [guideOpen, setGuideOpen] = useState(false);
  const [mentionInput, setMentionInput] = useState<string>(() => {
    return loadConnectorMention();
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

  const handleMentionBlur = () => {
    const norm = normalizeConnectorMention(mentionInput);
    setMentionInput(norm);
    saveConnectorMention(undefined, norm);
  };

  const handleResetMention = () => {
    setMentionInput(DEFAULT_CONNECTOR_MENTION);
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
    setPreviewTab("permission");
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
    if (!canOneClickInstall) {
      toast("请点击右上角「导出脚本」手动导入", "info");
      return;
    }
    setInstalling(true);
    try {
      let installUrl: string;
      let mentionLabel = effectiveMention;
      if (remoteAdminMode && inDesktop) {
        const src = await apiGet<UserscriptSourceResponse>(
          `/api/userscript/source?mention=${encodeURIComponent(effectiveMention)}`
        );
        mentionLabel = src.mention || effectiveMention;
        installUrl = await stageDesktopUserscriptInstall(src.content);
      } else {
        const res = await apiPost<UserscriptTicketResponse>("/api/userscript/ticket", {
          mention: effectiveMention,
        });
        mentionLabel = res.mention || effectiveMention;
        installUrl = res.installUrl;
      }
      const opened = await openExternalUrl(installUrl);
      if (opened) {
        toast(
          `已在浏览器打开安装页（默认注入 ${mentionLabel}），请在油猴页面点确认`,
          "success"
        );
      } else {
        const copied = await writeClipboardText(installUrl);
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

  const handleToggleGuide = () => {
    const next = !guideOpen;
    setGuideOpen(next);
    if (next) {
      setPreviewTab("permission");
    }
  };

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
        headActionsSlot &&
        createPortal(
          <div className="nx-row nx-fade-in">{headActionsContent}</div>,
          headActionsSlot
        )}

      {!useExternalHead && <PageHead actions={headActionsContent} />}

      <div className="us-sheet">
        <div className="us-layout">
          {/* 左侧主栏：纯白画布 + 无边框柔灰岛屿 */}
          <div className="us-main">
            <div className="us-hero">
              <div className="us-hero__copy">
                <div className="us-hero__title-row">
                  <h2 className="us-hero__title">Gemini 油猴脚本</h2>
                  <span className="us-hero__ver">v1.8.4</span>
                </div>
              </div>

              <button
                type="button"
                className="us-install-pill"
                disabled={installing || !canOneClickInstall}
                title={
                  !canOneClickInstall
                    ? "请点右上角「导出脚本」手动导入"
                    : "唤起浏览器油猴确认页一键安装或覆盖更新"
                }
                onClick={() => void handleOneClickInstall()}
              >
                {installing
                  ? "正在拉起…"
                  : !canOneClickInstall
                    ? "请点右上角导出"
                    : "一键安装脚本"}
              </button>
            </div>

            {/* 岛屿 1：连接器自动注入名称（就地编辑，去掉冗余重复胶囊） */}
            <section className="us-group">
              <div className="us-eyebrow">自动注入</div>
              <div className="us-island">
                <div className="us-row">
                  <label className="us-row__left" htmlFor="us-mention-input">
                    <span className="us-at-glyph" aria-hidden="true">@</span>
                    <span className="us-row__label">连接器名称</span>
                  </label>

                  <div className="us-mention-editor">
                    <input
                      id="us-mention-input"
                      type="text"
                      className="us-mention-input"
                      value={mentionInput}
                      onChange={(e) => handleMentionChange(e.target.value)}
                      onBlur={handleMentionBlur}
                      placeholder={DEFAULT_CONNECTOR_MENTION}
                      aria-label="自定义连接器名称"
                    />
                    {isCustomMention ? (
                      <button
                        type="button"
                        className="us-reset-link"
                        onClick={handleResetMention}
                      >
                        默认
                      </button>
                    ) : null}
                  </div>
                </div>
              </div>
            </section>

            {/* 岛屿 2：首次配置（低频风险说明默认折叠） */}
            <section className="us-group">
              <div className="us-eyebrow">首次配置</div>
              <div className="us-island">
                <div className="us-row">
                  <span className="us-row__left">
                    <IconGlobe size={16} className="us-row__icon" />
                    <span className="us-row__label">浏览器</span>
                  </span>
                  <div className="us-seg" role="tablist" aria-label="选择浏览器">
                    <button
                      type="button"
                      role="tab"
                      aria-selected={browser === "chrome"}
                      className={browser === "chrome" ? "is-on" : ""}
                      onClick={() => setBrowser("chrome")}
                    >
                      Chrome
                    </button>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={browser === "edge"}
                      className={browser === "edge" ? "is-on" : ""}
                      onClick={() => setBrowser("edge")}
                    >
                      Edge
                    </button>
                  </div>
                </div>

                <div className="us-row">
                  <span className="us-row__left">
                    <IconPlug size={16} className="us-row__icon" />
                    <span className="us-row__label">Tampermonkey 扩展</span>
                  </span>
                  <button
                    type="button"
                    className="us-teal-link"
                    onClick={() => void handleOpenStore()}
                  >
                    前往商店 ›
                  </button>
                </div>

                <div className="us-row">
                  <button
                    type="button"
                    className="us-row__left us-guide-trigger"
                    aria-expanded={guideOpen}
                    onClick={handleToggleGuide}
                  >
                    <IconShield size={16} className="us-row__icon" />
                    <span className="us-row__label">允许运行用户脚本</span>
                    <span className="us-guide-hint" title={guideOpen ? "收起说明" : "展开说明"}>
                      <IconChevronDown
                        size={13}
                        className={`us-guide-chev ${guideOpen ? "is-open" : ""}`.trim()}
                      />
                    </span>
                  </button>

                  <button
                    type="button"
                    className="us-teal-link"
                    disabled={openingSettings !== null}
                    onClick={() => void handleOpenExtensionSettings()}
                  >
                    {openingSettings ? "正在打开…" : "打开设置 ›"}
                  </button>
                </div>

                <Collapse open={guideOpen} unmountOnExit={false}>
                  <div className="us-guide-body">
                    <p className="us-guide-text">
                      首次安装后在扩展详情页开启「允许运行用户脚本」并重启浏览器
                      {browser === "chrome"
                        ? "（旧版 Chrome < 138 改开扩展页「开发者模式」）"
                        : ""}
                      ，一键安装无需开启「允许访问文件网址」
                    </p>
                    <blockquote className="us-guide-quote">
                      此扩展程序将能够运行未经 Google
                      审核的代码。这可能不安全，仅在您清楚了解相关风险并确认操作安全的情况下，才应启用此功能。
                    </blockquote>
                    <div className="us-guide-url-row">
                      <code className="us-guide-url" title={currentBrowser.extDetailUrl}>
                        {currentBrowser.extDetailUrl}
                      </code>
                      <button
                        type="button"
                        className="us-teal-link is-sm"
                        onClick={() =>
                          void handleCopyText(
                            currentBrowser.extDetailUrl,
                            `${currentBrowser.name} 油猴设置页地址`
                          )
                        }
                      >
                        复制
                      </button>
                    </div>
                  </div>
                </Collapse>
              </div>
            </section>
          </div>

          {/* 右侧：纯净无框柔灰示意岛 */}
          <div className="us-side">
            <UserscriptPreviewCard
              effectiveMention={effectiveMention}
              previewTab={previewTab}
              onPreviewTabChange={setPreviewTab}
              browser={browser}
            />
          </div>
        </div>
      </div>
    </div>
  );
}
