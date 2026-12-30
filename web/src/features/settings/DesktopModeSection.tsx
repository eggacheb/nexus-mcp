import { useCallback, useEffect, useState } from "react";
import { IconEye, IconEyeOff, IconKey } from "../../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  ConfirmDialog,
  InfoTip,
  Modal,
  StatusIndicator,
  useToast,
} from "../../components/ui";
import type { StatusPayload } from "../../lib/api";
import {
  changeRemotePassword,
  enterLocalMode,
  getDesktopConnectionConfig,
  isTauriDesktop,
  listenDesktopConnectionChanged,
  loginRemoteAccount,
  logoutDesktopAccount,
  type DesktopMode,
} from "../../lib/tauriDesktop";

export interface DesktopModeSectionProps {
  status?: StatusPayload | null;
  onConnectionChanged?: () => void;
}

export function DesktopModeSection({ status, onConnectionChanged }: DesktopModeSectionProps) {
  const toast = useToast();
  const inTauri = isTauriDesktop();

  const [loading, setLoading] = useState(inTauri);
  const [savedMode, setSavedMode] = useState<DesktopMode>("local");
  const [savedRemoteUrl, setSavedRemoteUrl] = useState("");
  const [savedUsername, setSavedUsername] = useState("");
  const [savedRole, setSavedRole] = useState("");
  const [tokenConfigured, setTokenConfigured] = useState(false);
  const [localEngineAvailable, setLocalEngineAvailable] = useState(true);

  const [mode, setMode] = useState<DesktopMode>("local");
  const [editingRemote, setEditingRemote] = useState(false);

  const [serverUrl, setServerUrl] = useState("");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");

  const [showSecret, setShowSecret] = useState(false);
  const [saving, setSaving] = useState(false);

  const [pwModalOpen, setPwModalOpen] = useState(false);
  const [curPw, setCurPw] = useState("");
  const [newPw, setNewPw] = useState("");
  const [confirmPw, setConfirmPw] = useState("");
  const [changingPw, setChangingPw] = useState(false);
  const [confirmLogout, setConfirmLogout] = useState(false);

  const loadConfig = useCallback(async () => {
    if (!inTauri) return;
    try {
      const cfg = await getDesktopConnectionConfig();
      if (!cfg) return;
      const nextMode: DesktopMode =
        cfg.mode === "remote" || !cfg.localEngineAvailable ? "remote" : "local";
      const configured = Boolean(cfg.remoteTokenConfigured);
      setLocalEngineAvailable(cfg.localEngineAvailable);
      setSavedMode(cfg.mode);
      setSavedRemoteUrl(cfg.remoteUrl ?? "");
      setSavedUsername(cfg.remoteUsername ?? "");
      setSavedRole(cfg.remoteRole ?? "");
      setTokenConfigured(configured);
      setMode(nextMode);
      setServerUrl((cfg.remoteUrl ?? "").replace(/\/t\/[^/]+$/, ""));
      setUsername(cfg.remoteUsername ?? "");
      setPassword("");
      if (nextMode === "remote" && !configured) {
        setEditingRemote(true);
      }
    } catch {
      // ignore
    } finally {
      setLoading(false);
    }
  }, [inTauri]);

  useEffect(() => {
    if (!inTauri) return;
    void loadConfig();
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    void listenDesktopConnectionChanged(() => {
      if (!cancelled) void loadConfig();
    })
      .then((un) => {
        if (cancelled) un();
        else unlisten = un;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [inTauri, loadConfig]);

  if (!inTauri) return null;

  const isConnectedRemote =
    savedMode === "remote" && tokenConfigured && Boolean(savedRemoteUrl.trim());
  const effectiveUsername =
    savedUsername.trim() || status?.accountUsername?.trim() || "";
  const effectiveRole =
    savedRole.trim() || status?.accountRole || (status?.tenantsEnabled ? "admin" : "user");
  const canChangePassword =
    isConnectedRemote && Boolean(status?.passwordAuthEnabled);
  const serviceOnline = Boolean(status && status.service?.state === "running");
  const mcpPort = status?.service?.port ?? 8787;

  const trimmedUrl = serverUrl.trim();
  const trimmedUser = username.trim();

  const handleSelectMode = (next: DesktopMode) => {
    if (next === mode) return;
    if (next === "local" && !localEngineAvailable) return;
    setMode(next);
    if (next === "remote" && !isConnectedRemote) {
      setEditingRemote(true);
    }
  };

  const handleSwitchToLocal = async () => {
    if (!localEngineAvailable) return;
    setSaving(true);
    try {
      const info = await enterLocalMode(savedRemoteUrl);
      setSavedMode(info.mode);
      setEditingRemote(false);
      toast("已切回本机模式", "success");
      onConnectionChanged?.();
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    } finally {
      setSaving(false);
    }
  };

  const handleLogin = async () => {
    if (!trimmedUrl || !trimmedUser || !password) return;
    setSaving(true);
    try {
      const info = await loginRemoteAccount({
        serverUrl: trimmedUrl,
        username: trimmedUser,
        password,
      });
      setSavedMode(info.mode);
      setSavedRemoteUrl(info.remoteUrl);
      setSavedUsername(info.remoteUsername ?? trimmedUser);
      setSavedRole(info.remoteRole ?? "");
      setTokenConfigured(info.remoteTokenConfigured);
      setPassword("");
      setEditingRemote(false);
      toast(`已登录 ${info.remoteUsername || trimmedUser}`, "success");
      onConnectionChanged?.();
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    } finally {
      setSaving(false);
    }
  };

  const handleChangePassword = async () => {
    if (!curPw || !newPw) {
      toast("请填写当前密码与新密码", "error");
      return;
    }
    if (newPw.length < 8) {
      toast("新密码至少 8 位", "error");
      return;
    }
    if (newPw !== confirmPw) {
      toast("两次输入的新密码不一致", "error");
      return;
    }
    setChangingPw(true);
    try {
      await changeRemotePassword(curPw, newPw);
      setPwModalOpen(false);
      setCurPw("");
      setNewPw("");
      setConfirmPw("");
      toast("密码已更新，其余旧设备登录态已失效", "success");
      onConnectionChanged?.();
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    } finally {
      setChangingPw(false);
    }
  };

  const handleConfirmLogout = async () => {
    setConfirmLogout(false);
    setSaving(true);
    try {
      await logoutDesktopAccount();
      toast(savedMode === "remote" ? "已退出账号" : "已返回登录页", "info");
      onConnectionChanged?.();
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="st-group-card dm-card" aria-label="服务连接">
      <div className="dm-card__head">
        <div className="dm-card__head-left">
          <h2 className="dm-card__title">服务连接</h2>
          <InfoTip
            label="连接模式"
            items={[
              {
                label: "云端服务",
                desc: "登录已有云端账号，免配公网隧道，自动连接当前电脑",
              },
              {
                label: "本地二合一",
                desc: "在当前电脑独立运行，给网页 AI 使用需在下方开启公网隧道",
              },
            ]}
          />
        </div>
        <div className="nx-row" style={{ gap: 8 }}>
          {loading ? <span className="dm-card__meta">读取中…</span> : null}
          {localEngineAvailable ? (
            <div className="dm-mode-switch" role="radiogroup" aria-label="运行模式">
              <button
                type="button"
                role="radio"
                aria-checked={mode === "local"}
                disabled={saving}
                className={`dm-mode-switch__btn ${mode === "local" ? "is-active" : ""}`.trim()}
                onClick={() => handleSelectMode("local")}
              >
                本地二合一
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={mode === "remote"}
                disabled={saving}
                className={`dm-mode-switch__btn ${mode === "remote" ? "is-active" : ""}`.trim()}
                onClick={() => handleSelectMode("remote")}
              >
                云端服务
              </button>
            </div>
          ) : (
            <Badge tone="neutral">云端</Badge>
          )}
        </div>
      </div>

      {mode === "local" ? (
        savedMode !== "local" ? (
          <div className="dm-card__foot">
            <span className="dm-test-msg is-hint">切回本机运行</span>
            <Button variant="primary" disabled={saving} onClick={() => void handleSwitchToLocal()}>
              {saving ? "切换中…" : "确认切回"}
            </Button>
          </div>
        ) : (
          <div className="dm-row" style={{ borderBottom: 0 }}>
            <div className="dm-row__info">
              <div className="nx-row" style={{ gap: 8 }}>
                <StatusIndicator
                  tone={serviceOnline ? "success" : "neutral"}
                  label={serviceOnline ? "运行中" : "连接中"}
                />
                <CodeTag>{`127.0.0.1:${mcpPort}`}</CodeTag>
              </div>
            </div>
            <div className="dm-row__ctrl">
              <Button
                size="xs"
                variant="ghost"
                disabled={saving}
                onClick={() => setConfirmLogout(true)}
              >
                登录页
              </Button>
            </div>
          </div>
        )
      ) : isConnectedRemote && !editingRemote ? (
        <div className="dm-row" style={{ borderBottom: 0 }}>
          <div className="dm-row__info">
            <div className="nx-row" style={{ gap: 8 }}>
              <StatusIndicator
                tone={serviceOnline ? "success" : "warning"}
                label={serviceOnline ? "已连接" : "重连中"}
              />
              <CodeTag title={savedRemoteUrl}>{savedRemoteUrl}</CodeTag>
              {effectiveUsername && (
                <Badge tone={effectiveRole === "admin" ? "brand" : "neutral"}>
                  {effectiveRole === "admin"
                    ? `${effectiveUsername} · 管理员`
                    : effectiveUsername}
                </Badge>
              )}
            </div>
          </div>
          <div className="dm-row__ctrl">
            <div className="nx-row" style={{ gap: 6 }}>
              {canChangePassword && (
                <Button
                  size="xs"
                  variant="ghost"
                  disabled={saving}
                  onClick={() => {
                    setCurPw("");
                    setNewPw("");
                    setConfirmPw("");
                    setPwModalOpen(true);
                  }}
                >
                  <IconKey size={13} />
                  改密
                </Button>
              )}
              <Button
                size="xs"
                variant="standard"
                disabled={saving}
                onClick={() => {
                  setServerUrl(savedRemoteUrl.replace(/\/t\/[^/]+$/, ""));
                  setUsername(effectiveUsername);
                  setPassword("");
                  setEditingRemote(true);
                }}
              >
                切换
              </Button>
              <Button
                size="xs"
                variant="ghost"
                className="nx-btn--hover-danger"
                disabled={saving}
                onClick={() => setConfirmLogout(true)}
              >
                退出
              </Button>
            </div>
          </div>
        </div>
      ) : (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!saving) void handleLogin();
          }}
        >
          <div className="dm-row">
            <div className="dm-row__info">
              <label className="dm-row__title" htmlFor="dm-remote-url">
                服务器
              </label>
            </div>
            <div className="dm-row__ctrl dm-row__ctrl--field">
              <div className="nx-input-wrap dm-input">
                <input
                  id="dm-remote-url"
                  type="url"
                  className="nx-input-field is-mono"
                  value={serverUrl}
                  disabled={saving}
                  placeholder="https://nexus.example.com"
                  onChange={(e) => setServerUrl(e.target.value)}
                />
              </div>
            </div>
          </div>

          <div className="dm-row">
            <div className="dm-row__info">
              <label className="dm-row__title" htmlFor="dm-remote-user">
                账号
              </label>
            </div>
            <div className="dm-row__ctrl dm-row__ctrl--field">
              <div className="nx-input-wrap dm-input">
                <input
                  id="dm-remote-user"
                  type="text"
                  autoComplete="username"
                  className="nx-input-field is-mono"
                  value={username}
                  disabled={saving}
                  placeholder="用户名"
                  onChange={(e) => setUsername(e.target.value)}
                />
              </div>
            </div>
          </div>

          <div className="dm-row">
            <div className="dm-row__info">
              <label className="dm-row__title" htmlFor="dm-remote-pass">
                密码
              </label>
            </div>
            <div className="dm-row__ctrl dm-row__ctrl--field">
              <div className="nx-input-wrap dm-input">
                <input
                  id="dm-remote-pass"
                  type={showSecret ? "text" : "password"}
                  autoComplete="current-password"
                  className="nx-input-field is-mono"
                  value={password}
                  disabled={saving}
                  placeholder="密码"
                  onChange={(e) => setPassword(e.target.value)}
                />
                <button
                  type="button"
                  className="dm-eye-btn"
                  aria-label={showSecret ? "隐藏密码" : "显示密码"}
                  onClick={() => setShowSecret((v) => !v)}
                >
                  {showSecret ? <IconEyeOff size={15} /> : <IconEye size={15} />}
                </button>
              </div>
            </div>
          </div>

          <div className="dm-card__foot">
            <div className="dm-card__status" />
            <div className="dm-card__actions">
              {isConnectedRemote && (
                <Button
                  type="button"
                  variant="ghost"
                  disabled={saving}
                  onClick={() => {
                    setEditingRemote(false);
                    setPassword("");
                  }}
                >
                  取消
                </Button>
              )}
              <Button
                type="submit"
                variant="primary"
                disabled={saving || !trimmedUrl || !trimmedUser || !password}
              >
                {saving ? "连接中…" : "登录"}
              </Button>
            </div>
          </div>
        </form>
      )}

      <Modal
        open={pwModalOpen}
        title="修改密码"
        width={400}
        onClose={() => !changingPw && setPwModalOpen(false)}
        footer={
          <>
            <Button size="sm" disabled={changingPw} onClick={() => setPwModalOpen(false)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={changingPw || !curPw || !newPw || !confirmPw}
              onClick={() => void handleChangePassword()}
            >
              {changingPw ? "保存中…" : "确认"}
            </Button>
          </>
        }
      >
        <form
          className="nx-stack"
          onSubmit={(e) => {
            e.preventDefault();
            if (!changingPw) void handleChangePassword();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="dm-cur-pw">
              当前密码
            </label>
            <div className="nx-input-wrap dm-input">
              <input
                id="dm-cur-pw"
                type="password"
                autoComplete="current-password"
                className="nx-input-field is-mono"
                value={curPw}
                disabled={changingPw}
                onChange={(e) => setCurPw(e.target.value)}
                placeholder="输入当前密码"
              />
            </div>
          </div>
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="dm-new-pw">
              新密码
            </label>
            <div className="nx-input-wrap dm-input">
              <input
                id="dm-new-pw"
                type="password"
                autoComplete="new-password"
                className="nx-input-field is-mono"
                value={newPw}
                disabled={changingPw}
                onChange={(e) => setNewPw(e.target.value)}
                placeholder="至少 8 位"
              />
            </div>
          </div>
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="dm-confirm-pw">
              确认新密码
            </label>
            <div className="nx-input-wrap dm-input">
              <input
                id="dm-confirm-pw"
                type="password"
                autoComplete="new-password"
                className="nx-input-field is-mono"
                value={confirmPw}
                disabled={changingPw}
                onChange={(e) => setConfirmPw(e.target.value)}
                placeholder="再次输入新密码"
              />
            </div>
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <ConfirmDialog
        open={confirmLogout}
        danger={savedMode === "remote"}
        title={savedMode === "remote" ? "退出登录" : "返回登录页"}
        message={
          savedMode === "remote"
            ? "确定断开当前连接并返回登录页吗？"
            : "确定暂停本机服务并返回登录页吗？"
        }
        confirmLabel={savedMode === "remote" ? "退出" : "返回"}
        onConfirm={() => void handleConfirmLogout()}
        onCancel={() => setConfirmLogout(false)}
      />
    </section>
  );
}
