import { useCallback, useEffect, useState } from "react";
import { IconEye, IconEyeOff, IconKey } from "../../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  Modal,
  Switch,
  useToast,
} from "../../components/ui";
import type { StatusPayload } from "../../lib/api";
import {
  changeRemotePassword,
  getDesktopConnectionConfig,
  isTauriDesktop,
  listenDesktopConnectionChanged,
  loginRemoteAccount,
  saveDesktopConnectionConfig,
  testRemoteConnection,
  type DesktopMode,
  type RemoteConnectionTestResult,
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
  const [savedAttachLocalNode, setSavedAttachLocalNode] = useState(true);
  const [managedLocalNodeId, setManagedLocalNodeId] = useState<string | null>(null);
  const [tokenConfigured, setTokenConfigured] = useState(false);
  const [localEngineAvailable, setLocalEngineAvailable] = useState(true);

  const [mode, setMode] = useState<DesktopMode>("local");
  const [editingRemote, setEditingRemote] = useState(false);
  const [useTokenLogin, setUseTokenLogin] = useState(false);

  const [serverUrl, setServerUrl] = useState("");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [remoteToken, setRemoteToken] = useState("");
  const [attachLocalNode, setAttachLocalNode] = useState(true);

  const [showSecret, setShowSecret] = useState(false);
  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testResult, setTestResult] = useState<RemoteConnectionTestResult | null>(null);

  const [pwModalOpen, setPwModalOpen] = useState(false);
  const [curPw, setCurPw] = useState("");
  const [newPw, setNewPw] = useState("");
  const [confirmPw, setConfirmPw] = useState("");
  const [changingPw, setChangingPw] = useState(false);

  const loadConfig = useCallback(async () => {
    if (!inTauri) return;
    try {
      const cfg = await getDesktopConnectionConfig();
      if (!cfg) return;
      const nextMode: DesktopMode =
        cfg.mode === "remote" || !cfg.localEngineAvailable ? "remote" : "local";
      const configured = Boolean(cfg.remoteTokenConfigured) || Boolean(cfg.remoteToken);
      setLocalEngineAvailable(cfg.localEngineAvailable);
      setSavedMode(cfg.mode);
      setSavedRemoteUrl(cfg.remoteUrl ?? "");
      setSavedUsername(cfg.remoteUsername ?? "");
      setSavedRole(cfg.remoteRole ?? "");
      setSavedAttachLocalNode(cfg.mode === "remote" ? Boolean(cfg.attachLocalNode) : true);
      setManagedLocalNodeId(cfg.managedLocalNodeId ?? null);
      setTokenConfigured(configured);
      setMode(nextMode);
      setServerUrl(cfg.remoteUrl ?? "");
      setUsername(cfg.remoteUsername ?? "");
      setPassword("");
      setRemoteToken("");
      setAttachLocalNode(cfg.mode === "remote" ? Boolean(cfg.attachLocalNode) : true);
      if (nextMode === "remote" && !configured) {
        setEditingRemote(true);
      }
    } catch {
      // 忽略首次读取异常，保持表单可交互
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

  const trimmedUrl = serverUrl.trim();
  const trimmedUser = username.trim();

  const handleSelectMode = async (next: DesktopMode) => {
    if (next === mode) return;
    if (next === "local" && !localEngineAvailable) return;
    setMode(next);
    setTestResult(null);
    if (next === "remote") {
      setAttachLocalNode(savedMode === "remote" ? savedAttachLocalNode : true);
      if (!isConnectedRemote) {
        setEditingRemote(true);
      }
    }
  };

  const handleSwitchToLocal = async () => {
    if (!localEngineAvailable) return;
    setSaving(true);
    try {
      const info = await saveDesktopConnectionConfig({
        mode: "local",
        remoteUrl: savedRemoteUrl,
        remoteToken: "",
        attachLocalNode: savedAttachLocalNode,
      });
      setSavedMode(info.mode);
      setEditingRemote(false);
      toast("已切换至本地一体化模式", "success");
      onConnectionChanged?.();
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    } finally {
      setSaving(false);
    }
  };

  const handleToggleAttachNode = async (nextAttach: boolean) => {
    if (!isConnectedRemote) {
      setAttachLocalNode(nextAttach);
      return;
    }
    setSaving(true);
    try {
      const info = await saveDesktopConnectionConfig({
        mode: "remote",
        remoteUrl: savedRemoteUrl,
        remoteToken: "",
        attachLocalNode: nextAttach,
      });
      setSavedAttachLocalNode(info.attachLocalNode);
      setAttachLocalNode(info.attachLocalNode);
      setManagedLocalNodeId(info.managedLocalNodeId ?? null);
      toast(nextAttach ? "已接入本机为工作节点" : "已暂停本机工作节点", "success");
      onConnectionChanged?.();
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    } finally {
      setSaving(false);
    }
  };

  const handleLogin = async () => {
    if (!trimmedUrl) {
      toast("请先填写服务器地址", "error");
      return;
    }
    if (!trimmedUser || !password) {
      toast("请输入账号和密码", "error");
      return;
    }
    setSaving(true);
    try {
      const info = await loginRemoteAccount({
        serverUrl: trimmedUrl,
        username: trimmedUser,
        password,
        attachLocalNode,
      });
      setSavedMode(info.mode);
      setSavedRemoteUrl(info.remoteUrl);
      setSavedUsername(info.remoteUsername ?? trimmedUser);
      setSavedRole(info.remoteRole ?? "");
      setSavedAttachLocalNode(info.attachLocalNode);
      setManagedLocalNodeId(info.managedLocalNodeId ?? null);
      setTokenConfigured(info.remoteTokenConfigured);
      setPassword("");
      setEditingRemote(false);
      setTestResult(null);
      toast(
        info.attachLocalNode
          ? `已登录 ${info.remoteUsername || trimmedUser} 并自动接入本机节点`
          : `已登录 ${info.remoteUsername || trimmedUser}`,
        "success"
      );
      onConnectionChanged?.();
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    } finally {
      setSaving(false);
    }
  };

  const handleTestToken = async () => {
    if (!trimmedUrl) {
      toast("请先填写服务器地址", "error");
      return;
    }
    setTesting(true);
    setTestResult(null);
    try {
      const res = await testRemoteConnection(trimmedUrl, remoteToken.trim());
      setTestResult(res);
      if (res.ok) {
        toast(`连接测试通过（${res.latencyMs} ms）`, "success");
      } else {
        toast(res.error || "远程服务端连接失败", "error");
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setTestResult({ ok: false, latencyMs: 0, error: msg });
      toast(msg, "error");
    } finally {
      setTesting(false);
    }
  };

  const handleSaveTokenMode = async () => {
    if (!trimmedUrl) {
      toast("请填写服务器地址", "error");
      return;
    }
    setSaving(true);
    try {
      const info = await saveDesktopConnectionConfig({
        mode: "remote",
        remoteUrl: trimmedUrl,
        remoteToken: remoteToken.trim(),
        attachLocalNode,
      });
      setSavedMode(info.mode);
      setSavedRemoteUrl(info.remoteUrl);
      setSavedAttachLocalNode(info.attachLocalNode);
      setManagedLocalNodeId(info.managedLocalNodeId ?? null);
      setTokenConfigured(info.remoteTokenConfigured);
      setRemoteToken("");
      setEditingRemote(false);
      toast("已连接云端服务端", "success");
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
      toast("新密码长度至少需要 8 位", "error");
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
      toast("密码已更新，其余旧设备登录态已自动失效", "success");
      onConnectionChanged?.();
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    } finally {
      setChangingPw(false);
    }
  };

  return (
    <section className="st-group-card dm-card" aria-label="服务连接">
      <div className="dm-card__head">
        <div className="dm-card__head-left">
          <h2 className="dm-card__title">服务连接</h2>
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
                onClick={() => void handleSelectMode("local")}
              >
                本地一体化
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={mode === "remote"}
                disabled={saving}
                className={`dm-mode-switch__btn ${mode === "remote" ? "is-active" : ""}`.trim()}
                onClick={() => void handleSelectMode("remote")}
              >
                云端服务
              </button>
            </div>
          ) : (
            <Badge tone="neutral">纯客户端</Badge>
          )}
        </div>
      </div>

      {mode === "local" ? (
        savedMode !== "local" ? (
          <div className="dm-card__foot">
            <div className="dm-card__status">
              <span className="dm-test-msg is-hint">切回本机内置引擎运行</span>
            </div>
            <div className="dm-card__actions">
              <Button variant="primary" disabled={saving} onClick={() => void handleSwitchToLocal()}>
                {saving ? "切换中…" : "切回本地一体化"}
              </Button>
            </div>
          </div>
        ) : null
      ) : isConnectedRemote && !editingRemote ? (
        <>
          <div className="dm-row">
            <div className="dm-row__info">
              <div className="nx-row" style={{ gap: 8 }}>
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
                    改密码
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
                    setRemoteToken("");
                    setUseTokenLogin(false);
                    setTestResult(null);
                    setEditingRemote(true);
                  }}
                >
                  切换账号
                </Button>
              </div>
            </div>
          </div>

          <div className="dm-row">
            <div className="dm-row__info">
              <div className="nx-row" style={{ gap: 8 }}>
                <span className="dm-row__title">本机作为工作节点</span>
                {savedAttachLocalNode && managedLocalNodeId && (
                  <Badge tone="neutral">{managedLocalNodeId}</Badge>
                )}
              </div>
            </div>
            <div className="dm-row__ctrl">
              <Switch
                checked={savedAttachLocalNode}
                disabled={saving}
                label="本机作为工作节点接入该服务端"
                onChange={(v) => void handleToggleAttachNode(v)}
              />
            </div>
          </div>
        </>
      ) : (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (saving) return;
            if (useTokenLogin) {
              void handleSaveTokenMode();
            } else {
              void handleLogin();
            }
          }}
        >
          <div className="dm-row">
            <div className="dm-row__info">
              <label className="dm-row__title" htmlFor="dm-remote-url">
                服务器地址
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
                  onChange={(e) => {
                    setServerUrl(e.target.value);
                    setTestResult(null);
                  }}
                />
              </div>
            </div>
          </div>

          {!useTokenLogin ? (
            <>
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
                      placeholder="admin 或你的用户名"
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
                      placeholder="输入登录密码"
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
            </>
          ) : (
            <div className="dm-row">
              <div className="dm-row__info">
                <label className="dm-row__title" htmlFor="dm-remote-token">
                  访问令牌
                </label>
              </div>
              <div className="dm-row__ctrl dm-row__ctrl--field">
                <div className="nx-input-wrap dm-input">
                  <input
                    id="dm-remote-token"
                    type={showSecret ? "text" : "password"}
                    autoComplete="off"
                    className="nx-input-field is-mono"
                    value={remoteToken}
                    disabled={saving}
                    placeholder={tokenConfigured ? "留空沿用已保存令牌" : "输入远程访问令牌"}
                    onChange={(e) => {
                      setRemoteToken(e.target.value);
                      setTestResult(null);
                    }}
                  />
                  <button
                    type="button"
                    className="dm-eye-btn"
                    aria-label={showSecret ? "隐藏令牌" : "显示令牌"}
                    onClick={() => setShowSecret((v) => !v)}
                  >
                    {showSecret ? <IconEyeOff size={15} /> : <IconEye size={15} />}
                  </button>
                </div>
              </div>
            </div>
          )}

          <div className="dm-row">
            <div className="dm-row__info">
              <div className="dm-row__title">本机作为工作节点</div>
            </div>
            <div className="dm-row__ctrl">
              <Switch
                checked={attachLocalNode}
                disabled={saving}
                label="登录后自动将本机配对为工作节点"
                onChange={setAttachLocalNode}
              />
            </div>
          </div>

          <div className="dm-card__foot">
            <div className="dm-card__status">
              {testResult ? (
                testResult.ok ? (
                  <span className="dm-test-msg is-ok">
                    <span className="dm-test-dot is-ok" aria-hidden="true" />
                    连接正常 · {testResult.latencyMs} ms
                  </span>
                ) : (
                  <span className="dm-test-msg is-err">
                    <span className="dm-test-dot is-err" aria-hidden="true" />
                    {testResult.error || "连接失败"}
                  </span>
                )
              ) : (
                <button
                  type="button"
                  className="nx-btn nx-btn--ghost nx-btn--xs"
                  onClick={() => {
                    setUseTokenLogin((v) => !v);
                    setTestResult(null);
                  }}
                >
                  {useTokenLogin ? "改用账号密码登录" : "改用访问令牌"}
                </button>
              )}
            </div>

            <div className="dm-card__actions">
              {isConnectedRemote && (
                <Button
                  type="button"
                  variant="ghost"
                  disabled={saving}
                  onClick={() => {
                    setEditingRemote(false);
                    setPassword("");
                    setRemoteToken("");
                    setTestResult(null);
                  }}
                >
                  取消
                </Button>
              )}
              {useTokenLogin && (
                <Button
                  type="button"
                  variant="standard"
                  disabled={testing || saving || !trimmedUrl}
                  onClick={() => void handleTestToken()}
                >
                  {testing ? "测试中…" : "测试连接"}
                </Button>
              )}
              <Button
                type="submit"
                variant="primary"
                disabled={
                  saving ||
                  testing ||
                  !trimmedUrl ||
                  (!useTokenLogin && (!trimmedUser || !password))
                }
              >
                {saving ? "连接中…" : useTokenLogin ? "保存并连接" : "登录并连接"}
              </Button>
            </div>
          </div>
        </form>
      )}

      <Modal
        open={pwModalOpen}
        title="修改登录密码"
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
              {changingPw ? "保存中…" : "确认修改"}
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
    </section>
  );
}
