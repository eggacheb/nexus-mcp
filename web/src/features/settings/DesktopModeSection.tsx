import { useCallback, useEffect, useState } from "react";
import { IconEye, IconEyeOff } from "../../components/Icons";
import { Button, Switch, useToast } from "../../components/ui";
import {
  getDesktopConnectionConfig,
  isTauriDesktop,
  listenDesktopConnectionChanged,
  saveDesktopConnectionConfig,
  testRemoteConnection,
  type DesktopMode,
  type RemoteConnectionTestResult,
} from "../../lib/tauriDesktop";

export interface DesktopModeSectionProps {
  onConnectionChanged?: () => void;
}

export function DesktopModeSection({ onConnectionChanged }: DesktopModeSectionProps) {
  const toast = useToast();
  const inTauri = isTauriDesktop();

  const [loading, setLoading] = useState(inTauri);
  const [savedMode, setSavedMode] = useState<DesktopMode>("local");
  const [savedRemoteUrl, setSavedRemoteUrl] = useState("");
  const [savedAttachLocalNode, setSavedAttachLocalNode] = useState(false);
  const [tokenConfigured, setTokenConfigured] = useState(false);

  const [mode, setMode] = useState<DesktopMode>("local");
  const [remoteUrl, setRemoteUrl] = useState("");
  const [remoteToken, setRemoteToken] = useState("");
  const [attachLocalNode, setAttachLocalNode] = useState(false);
  const [localEngineAvailable, setLocalEngineAvailable] = useState(true);

  const [showToken, setShowToken] = useState(false);
  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testResult, setTestResult] = useState<RemoteConnectionTestResult | null>(null);

  const loadConfig = useCallback(async () => {
    if (!inTauri) return;
    try {
      const cfg = await getDesktopConnectionConfig();
      if (!cfg) return;
      const nextMode: DesktopMode =
        cfg.mode === "remote" || !cfg.localEngineAvailable ? "remote" : "local";
      setLocalEngineAvailable(cfg.localEngineAvailable);
      setSavedMode(cfg.mode);
      setSavedRemoteUrl(cfg.remoteUrl ?? "");
      setSavedAttachLocalNode(Boolean(cfg.attachLocalNode));
      const configured = Boolean(cfg.remoteTokenConfigured) || Boolean(cfg.remoteToken);
      setTokenConfigured(configured);
      setMode(nextMode);
      setRemoteUrl(cfg.remoteUrl ?? "");
      setRemoteToken("");
      setAttachLocalNode(Boolean(cfg.attachLocalNode));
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

  const trimmedUrl = remoteUrl.trim();
  const isDirty =
    mode !== savedMode ||
    trimmedUrl !== savedRemoteUrl.trim() ||
    attachLocalNode !== savedAttachLocalNode ||
    (mode === "remote" && remoteToken.trim().length > 0);

  const handleSelectMode = (next: DesktopMode) => {
    if (next === "local" && !localEngineAvailable) return;
    setMode(next);
    setTestResult(null);
  };

  const handleTest = async () => {
    if (!trimmedUrl) {
      toast("请先填写远程服务端地址", "error");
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

  const handleSave = async () => {
    if (mode === "local" && !localEngineAvailable) {
      toast("当前环境未包含本地引擎，请使用远程纯客户端模式", "error");
      return;
    }
    if (mode === "remote" && !trimmedUrl) {
      toast("请填写远程服务端地址", "error");
      return;
    }
    setSaving(true);
    try {
      const info = await saveDesktopConnectionConfig({
        mode,
        remoteUrl: trimmedUrl,
        remoteToken: remoteToken.trim(),
        attachLocalNode,
      });
      setSavedMode(info.mode);
      setSavedRemoteUrl(info.remoteUrl);
      setSavedAttachLocalNode(info.attachLocalNode);
      setTokenConfigured(info.remoteTokenConfigured);
      setRemoteToken("");
      setLocalEngineAvailable(info.localEngineAvailable);
      toast(
        info.mode === "remote"
          ? "已切换至远程纯客户端模式"
          : "已切换至本地一体化模式",
        "success"
      );
      onConnectionChanged?.();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      toast(msg, "error");
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="st-group-card dm-card" aria-label="桌面运行模式设置">
      <div className="dm-card__head">
        <div className="dm-card__head-left">
          <h2 className="dm-card__title">桌面运行模式</h2>
        </div>
        {loading ? <span className="dm-card__meta">读取中…</span> : null}
      </div>

      <div className="dm-row">
        <div className="dm-row__info">
          <div className="dm-row__title">运行模式</div>
          {!localEngineAvailable ? (
            <div className="dm-row__warn">
              当前安装包不含本地主控，仅支持远程纯客户端模式
            </div>
          ) : null}
        </div>
        <div className="dm-row__ctrl">
          <div className="dm-mode-switch" role="radiogroup" aria-label="桌面运行模式">
            <button
              type="button"
              role="radio"
              aria-checked={mode === "local"}
              disabled={!localEngineAvailable || saving}
              title={
                localEngineAvailable
                  ? "使用本机内置引擎运行"
                  : "当前环境未检测到本地引擎"
              }
              className={`dm-mode-switch__btn ${mode === "local" ? "is-active" : ""}`.trim()}
              onClick={() => handleSelectMode("local")}
            >
              本地一体化
            </button>
            <button
              type="button"
              role="radio"
              aria-checked={mode === "remote"}
              disabled={saving}
              className={`dm-mode-switch__btn ${mode === "remote" ? "is-active" : ""}`.trim()}
              onClick={() => handleSelectMode("remote")}
            >
              远程纯客户端
            </button>
          </div>
        </div>
      </div>

      {mode === "remote" ? (
        <>
          <div className="dm-row">
            <div className="dm-row__info">
              <label className="dm-row__title" htmlFor="dm-remote-url">
                无头服务端地址
              </label>
            </div>
            <div className="dm-row__ctrl dm-row__ctrl--field">
              <div className="nx-input-wrap dm-input">
                <input
                  id="dm-remote-url"
                  type="url"
                  className="nx-input-field is-mono"
                  value={remoteUrl}
                  disabled={saving}
                  placeholder="https://mcp.example.com 或 .../t/alice"
                  onChange={(e) => {
                    setRemoteUrl(e.target.value);
                    setTestResult(null);
                  }}
                />
              </div>
            </div>
          </div>

          <div className="dm-row">
            <div className="dm-row__info">
              <label className="dm-row__title" htmlFor="dm-remote-token">
                远程管理令牌
              </label>
            </div>
            <div className="dm-row__ctrl dm-row__ctrl--field">
              <div className="nx-input-wrap dm-input">
                <input
                  id="dm-remote-token"
                  type={showToken ? "text" : "password"}
                  autoComplete="off"
                  className="nx-input-field is-mono"
                  value={remoteToken}
                  disabled={saving}
                  placeholder={
                    tokenConfigured ? "已保存（留空保持不变）" : "输入远程管理令牌"
                  }
                  onChange={(e) => {
                    setRemoteToken(e.target.value);
                    setTestResult(null);
                  }}
                />
                <button
                  type="button"
                  className="dm-eye-btn"
                  aria-label={showToken ? "隐藏令牌" : "显示令牌"}
                  title={showToken ? "隐藏令牌" : "显示令牌"}
                  onClick={() => setShowToken((v) => !v)}
                >
                  {showToken ? <IconEyeOff size={15} /> : <IconEye size={15} />}
                </button>
              </div>
            </div>
          </div>

          <div className="dm-row">
            <div className="dm-row__info">
              <div className="dm-row__title">本机作为工作节点接入</div>
              <div className="nx-muted" style={{ fontSize: 12 }}>
                保存时自动完成本机节点配对并常驻在线
              </div>
            </div>
            <div className="dm-row__ctrl">
              <Switch
                checked={attachLocalNode}
                disabled={saving}
                label="同时将本机作为工作节点接入该服务端"
                onChange={setAttachLocalNode}
              />
            </div>
          </div>
        </>
      ) : null}

      <div className="dm-card__foot">
        <div className="dm-card__status">
          {testResult ? (
            testResult.ok ? (
              <span className="dm-test-msg is-ok">
                <span className="dm-test-dot is-ok" aria-hidden="true" />
                连接正常 · {testResult.latencyMs} ms
                {testResult.version ? ` · v${testResult.version}` : ""}
                {typeof testResult.mcpPort === "number"
                  ? ` · MCP :${testResult.mcpPort}`
                  : ""}
                {typeof testResult.nodeCount === "number"
                  ? ` · ${testResult.nodeCount} 个节点`
                  : ""}
              </span>
            ) : (
              <span className="dm-test-msg is-err">
                <span className="dm-test-dot is-err" aria-hidden="true" />
                连接失败：{testResult.error || "无法访问远程服务端"}
              </span>
            )
          ) : isDirty ? (
            <span className="dm-test-msg is-hint">未保存更改</span>
          ) : null}
        </div>

        <div className="dm-card__actions">
          {mode === "remote" ? (
            <Button
              variant="standard"
              disabled={testing || saving || !trimmedUrl}
              onClick={() => void handleTest()}
            >
              {testing ? "测试中…" : "测试连接"}
            </Button>
          ) : null}
          <Button
            variant="primary"
            disabled={
              saving ||
              testing ||
              (mode === "remote" && !trimmedUrl) ||
              (mode === "local" && !localEngineAvailable)
            }
            onClick={() => void handleSave()}
          >
            {saving ? "切换中…" : "保存并切换"}
          </Button>
        </div>
      </div>
    </section>
  );
}
