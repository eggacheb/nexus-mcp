import type React from "react";
import { useState } from "react";
import type { ThemeMode } from "../../design/theme";
import {
  IconEye,
  IconEyeOff,
  IconHelpCircle,
  IconMoon,
  IconNexusLogo,
  IconSun,
} from "../../components/Icons";
import { Button, useToast } from "../../components/ui";
import { apiPost, HttpStatusError } from "../../lib/api";
import { GITHUB_RELEASES_LATEST_URL, normalizeReleaseVersion } from "../../lib/releaseLinks";
import { openAppUpdater } from "../updater/UpdateModal";
import {
  loginRemoteAccount,
  markDesktopInitialized,
  openExternalUrl,
  type DesktopMode,
  type TauriWindowChromeController,
} from "../../lib/tauriDesktop";

export interface OnboardingScreenProps {
  chrome: TauriWindowChromeController | null;
  resolvedTheme: "light" | "dark";
  themeMode: ThemeMode;
  onCycleTheme: (e?: React.MouseEvent<HTMLButtonElement>) => void;
  onCompleted: () => void;
  previewMode?: boolean;
  onExitPreview?: () => void;
}

const MODE_OPTIONS: { value: DesktopMode; label: string; tip: string }[] = [
  { value: "remote", label: "云端服务", tip: "登录已部署的云端服务，免配公网隧道，数据与记录仅存本机" },
  { value: "local", label: "本机运行", tip: "直接在本机运行，免登录免部署，按需再开隧道" },
];

function extractMinVersionFromMessage(msg: string): string | null {
  const match = msg.match(/\bv(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)/i);
  if (!match) return null;
  const normalized = normalizeReleaseVersion(match[1]);
  return normalized || null;
}

export function OnboardingScreen({
  chrome,
  resolvedTheme,
  themeMode,
  onCycleTheme,
  onCompleted,
  previewMode = false,
  onExitPreview,
}: OnboardingScreenProps) {
  const toast = useToast();
  const localAvailable = chrome ? chrome.localEngineAvailable : true;
  const versionLabel = chrome?.version ? `v${chrome.version}` : "v2.1.0";

  const [tab, setTab] = useState<DesktopMode>("remote");
  const [serverUrl, setServerUrl] = useState(() =>
    (chrome?.remoteUrl ?? "").replace(/\/t\/[^/]+$/, "")
  );
  const [username, setUsername] = useState(() => chrome?.remoteUsername ?? "");
  const [password, setPassword] = useState("");
  const [showSecret, setShowSecret] = useState(false);
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [upgradeNeeded, setUpgradeNeeded] = useState(false);
  const [requiredMinVersion, setRequiredMinVersion] = useState<string | null>(null);

  const trimmedUrl = serverUrl.trim();
  const trimmedUser = username.trim();

  const clearError = () => {
    setErrorMsg(null);
    setUpgradeNeeded(false);
    setRequiredMinVersion(null);
  };

  const handleSubmitCloud = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busy) return;
    if (!trimmedUrl) {
      setUpgradeNeeded(false);
      setRequiredMinVersion(null);
      setErrorMsg("请填写服务器地址");
      return;
    }
    if (!trimmedUser || !password) {
      setUpgradeNeeded(false);
      setRequiredMinVersion(null);
      setErrorMsg("请填写账号和密码");
      return;
    }
    if (previewMode || !chrome) {
      toast("预览模式：已模拟登录", "success");
      onExitPreview?.();
      return;
    }

    setBusy(true);
    clearError();
    try {
      if (localAvailable) {
        const res = await apiPost<{ ok?: boolean; username?: string }>("/api/relay/login", {
          serverUrl: trimmedUrl,
          username: trimmedUser,
          password,
        });
        await markDesktopInitialized();
        toast(`已登录 ${res?.username || trimmedUser}`, "success");
      } else {
        const info = await loginRemoteAccount({
          serverUrl: trimmedUrl,
          username: trimmedUser,
          password,
        });
        toast(`已登录 ${info.remoteUsername || trimmedUser}`, "success");
      }
      setPassword("");
      onCompleted();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      const isUpgrade426 =
        (err instanceof HttpStatusError && err.status === 426) ||
        /客户端版本过低|升级至\s*v\d+\.\d+\.\d+/i.test(msg);
      if (isUpgrade426) {
        setUpgradeNeeded(true);
        setRequiredMinVersion(extractMinVersionFromMessage(msg));
      }
      setErrorMsg(msg);
    } finally {
      setBusy(false);
    }
  };

  const handleEnterLocal = async () => {
    if (busy || !localAvailable) return;
    if (previewMode || !chrome) {
      toast("预览模式：已模拟进入本机模式", "success");
      onExitPreview?.();
      return;
    }
    setBusy(true);
    clearError();
    try {
      await markDesktopInitialized();
      toast("已进入本机工作台", "success");
      onCompleted();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const themeTitle =
    themeMode === "system"
      ? "主题：跟随系统"
      : themeMode === "dark"
      ? "主题：深色"
      : "主题：浅色";

  return (
    <main className="ob-stage" aria-label="登录">
      <div className="ob-top-tools">
        {previewMode && onExitPreview && (
          <Button size="xs" variant="ghost" onClick={onExitPreview}>
            退出预览
          </Button>
        )}
        <Button
          size="xs"
          variant="ghost"
          title={themeTitle}
          aria-label={themeTitle}
          onClick={onCycleTheme}
        >
          {resolvedTheme === "dark" ? <IconMoon size={15} /> : <IconSun size={15} />}
        </Button>
      </div>

      <section className="ob-sheet">
        <header className="ob-head">
          <div className="ob-brand-row">
            <span className="ob-brand">
              <IconNexusLogo size={22} theme={resolvedTheme} />
              <span>Nexus MCP</span>
            </span>
            <span className="ob-ver-pill">{versionLabel}</span>
          </div>
          <p className="ob-tagline">将本机代码与终端安全接入网页 AI</p>
        </header>

        {localAvailable && (
          <div
            className="ob-mode-seg"
            role="tablist"
            aria-label="运行模式"
            data-active={tab}
          >
            <span
              className="ob-mode-seg__thumb"
              aria-hidden="true"
              style={{
                transform: tab === "local" ? "translateX(100%)" : "translateX(0%)",
              }}
            />
            {MODE_OPTIONS.map((opt) => {
              const active = tab === opt.value;
              return (
                <button
                  key={opt.value}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  disabled={busy}
                  className={`ob-mode-seg__btn ${active ? "is-active" : ""}`.trim()}
                  onClick={() => {
                    setTab(opt.value);
                    clearError();
                  }}
                >
                  <span className="ob-mode-seg__title">{opt.label}</span>
                  <span className="ob-mode-seg__help" aria-label={opt.tip}>
                    <IconHelpCircle size={13} className="ob-mode-seg__q" />
                    <span className="ob-mode-seg__tip" role="tooltip">
                      {opt.tip}
                    </span>
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {errorMsg && (
          <div className="ob-error" role="alert">
            <span>{errorMsg}</span>
            {upgradeNeeded && (
              <button
                type="button"
                className="st-cell-link"
                style={{ marginLeft: 8 }}
                onClick={() => {
                  if (localAvailable) {
                    openAppUpdater({
                      check: true,
                      required: true,
                      minVersion: requiredMinVersion,
                    });
                  } else {
                    void openExternalUrl(GITHUB_RELEASES_LATEST_URL);
                  }
                }}
              >
                立即更新
              </button>
            )}
          </div>
        )}

        <div className="ob-pane-stack">
          {/* 云端服务面板 */}
          <form
            className={`ob-pane ${tab === "remote" ? "is-active" : ""}`.trim()}
            aria-hidden={tab !== "remote"}
            onSubmit={(e) => void handleSubmitCloud(e)}
          >
            <div className="ob-fields">
              <div className="ob-field">
                <label className="ob-field__label" htmlFor="ob-server-url">
                  服务器
                </label>
                <div className="ob-input-wrap">
                  <input
                    id="ob-server-url"
                    type="url"
                    className="is-mono"
                    tabIndex={tab === "remote" ? 0 : -1}
                    autoFocus={!serverUrl}
                    disabled={busy}
                    value={serverUrl}
                    placeholder="https://nexus.example.com"
                    onChange={(e) => {
                      setServerUrl(e.target.value);
                      clearError();
                    }}
                  />
                </div>
              </div>

              <div className="ob-field">
                <label className="ob-field__label" htmlFor="ob-username">
                  账号
                </label>
                <div className="ob-input-wrap">
                  <input
                    id="ob-username"
                    type="text"
                    autoComplete="username"
                    className="is-mono"
                    tabIndex={tab === "remote" ? 0 : -1}
                    autoFocus={Boolean(serverUrl) && !username}
                    disabled={busy}
                    value={username}
                    placeholder="用户名"
                    onChange={(e) => {
                      setUsername(e.target.value);
                      clearError();
                    }}
                  />
                </div>
              </div>

              <div className="ob-field">
                <label className="ob-field__label" htmlFor="ob-password">
                  密码
                </label>
                <div className="ob-input-wrap">
                  <input
                    id="ob-password"
                    type={showSecret ? "text" : "password"}
                    autoComplete="current-password"
                    className="is-mono"
                    tabIndex={tab === "remote" ? 0 : -1}
                    autoFocus={Boolean(serverUrl) && Boolean(username)}
                    disabled={busy}
                    value={password}
                    placeholder="密码"
                    onChange={(e) => {
                      setPassword(e.target.value);
                      clearError();
                    }}
                  />
                  <button
                    type="button"
                    className="dm-eye-btn"
                    tabIndex={tab === "remote" ? 0 : -1}
                    aria-label={showSecret ? "隐藏密码" : "显示密码"}
                    onClick={() => setShowSecret((v) => !v)}
                  >
                    {showSecret ? <IconEyeOff size={15} /> : <IconEye size={15} />}
                  </button>
                </div>
              </div>
            </div>

            <button
              type="submit"
              className="ob-submit"
              tabIndex={tab === "remote" ? 0 : -1}
              disabled={busy || !trimmedUrl || !trimmedUser || !password}
            >
              {busy ? "连接中…" : "登录"}
            </button>
          </form>

          {/* 本机运行面板（单张纯白三行规格表，与云端 3 栏表单严格等宽等高） */}
          {localAvailable && (
            <div
              className={`ob-pane ${tab === "local" ? "is-active" : ""}`.trim()}
              aria-hidden={tab !== "local"}
            >
              <dl className="ob-local-sheet">
                <div className="ob-local-row">
                  <dt className="ob-local-row__k">即开即用</dt>
                  <dd className="ob-local-row__v">免登录免部署，直接管理本机目录</dd>
                </div>
                <div className="ob-local-row">
                  <dt className="ob-local-row__k is-accent">优势</dt>
                  <dd className="ob-local-row__v">零云端成本，数据与记录仅存本机</dd>
                </div>
                <div className="ob-local-row">
                  <dt className="ob-local-row__k">留意</dt>
                  <dd className="ob-local-row__v">网页 AI 需自配隧道，休眠即断开</dd>
                </div>
              </dl>

              <button
                type="button"
                className="ob-submit"
                tabIndex={tab === "local" ? 0 : -1}
                disabled={busy}
                onClick={() => void handleEnterLocal()}
              >
                {busy ? "启动中…" : "进入本机模式"}
              </button>
            </div>
          )}
        </div>

        {localAvailable && (
          <p className="ob-switch-tip">运行模式可随时在「系统设置」中切换</p>
        )}
      </section>
    </main>
  );
}
