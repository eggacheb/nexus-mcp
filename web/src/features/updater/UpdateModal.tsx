import { useCallback, useEffect, useRef, useState } from "react";
import { apiGet, apiPost, formatByteSize, type UpdateSnapshot } from "../../lib/api";
import { GITHUB_RELEASES_LATEST_URL, isVersionBelow } from "../../lib/releaseLinks";
import { openExternalUrl } from "../../lib/tauriDesktop";
import { IconDownload, IconExternalLink, IconRefresh } from "../../components/Icons";
import { Badge, Button, Modal, useToast } from "../../components/ui";

const OPEN_UPDATER_EVENT = "nexus:open-updater";

interface OpenUpdaterOptions {
  check?: boolean;
  required?: boolean;
  minVersion?: string | null;
}

export function openAppUpdater(options?: OpenUpdaterOptions) {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent(OPEN_UPDATER_EVENT, { detail: options ?? {} }));
}

export interface UseAppUpdaterOptions {
  enabled: boolean;
  relayUpdateRequired?: boolean;
  relayMinVersion?: string | null;
}

function isActiveInstallStage(stage?: string): boolean {
  return stage === "downloading" || stage === "verifying" || stage === "installing";
}

export function useAppUpdater({
  enabled,
  relayUpdateRequired = false,
  relayMinVersion = null,
}: UseAppUpdaterOptions) {
  const toast = useToast();
  const [update, setUpdate] = useState<UpdateSnapshot | null>(null);
  const [open, setOpen] = useState(false);
  const [checking, setChecking] = useState(false);
  const [startingInstall, setStartingInstall] = useState(false);
  const [forcedByLogin, setForcedByLogin] = useState(false);
  const [forcedMinVersion, setForcedMinVersion] = useState<string | null>(null);

  const autoCheckedRef = useRef(false);
  const promptedRequiredRef = useRef(false);
  const startingInstallRef = useRef(false);
  const updateRef = useRef<UpdateSnapshot | null>(null);
  updateRef.current = update;
  const policyRef = useRef({
    relayUpdateRequired,
    relayMinVersion,
    forcedByLogin,
    forcedMinVersion,
  });
  policyRef.current = {
    relayUpdateRequired,
    relayMinVersion,
    forcedByLogin,
    forcedMinVersion,
  };

  const closeModal = useCallback(() => {
    setOpen(false);
    setForcedByLogin(false);
    setForcedMinVersion(null);
  }, []);

  const loadStatus = useCallback(async () => {
    try {
      const snap = await apiGet<UpdateSnapshot>("/api/update/status");
      setUpdate(snap);
      return snap;
    } catch {
      return null;
    }
  }, []);

  const checkNow = useCallback(
    async (silent = false) => {
      if (startingInstallRef.current || isActiveInstallStage(updateRef.current?.state)) {
        return updateRef.current;
      }
      setChecking(true);
      try {
        const snap = await apiPost<UpdateSnapshot>("/api/update/check", {});
        setUpdate(snap);
        if (!silent) {
          const policy = policyRef.current;
          const req = Boolean(
            snap.required || policy.relayUpdateRequired || policy.forcedByLogin
          );
          const minVer =
            policy.relayMinVersion || snap.minClientVersion || policy.forcedMinVersion || null;
          if (snap.state === "error" && snap.error) {
            toast(snap.error, "error");
          } else if (snap.hasUpdate && snap.latestVersion) {
            toast(`发现新版本 v${snap.latestVersion}`, "info");
          } else if (snap.latestVersion) {
            if (req) {
              toast(
                minVer
                  ? `GitHub 尚未发布满足 v${minVer} 的新版`
                  : "GitHub 尚未发布更高版本",
                "info"
              );
            } else {
              toast(`当前已是最新版本 v${snap.currentVersion}`, "success");
            }
          }
        }
        return snap;
      } catch (err) {
        if (!silent) {
          toast((err as Error).message || "检查更新失败", "error");
        }
        return null;
      } finally {
        setChecking(false);
      }
    },
    [toast]
  );

  const startInstall = useCallback(async () => {
    if (startingInstallRef.current) return;
    const current = updateRef.current;
    if (!current?.hasUpdate || !current.downloadUrl) {
      return;
    }
    startingInstallRef.current = true;
    setStartingInstall(true);
    try {
      const res = await apiPost<{ ok?: boolean; update?: UpdateSnapshot }>(
        "/api/update/install",
        {}
      );
      if (res?.update) {
        setUpdate(res.update);
      } else {
        await loadStatus();
      }
      toast("已开始下载并校验更新包，完成后将自动重启", "info");
    } catch (err) {
      const msg = (err as Error).message || "启动自动更新失败";
      toast(msg, "error");
      const fresh = await loadStatus();
      if (!fresh || isActiveInstallStage(fresh.state)) {
        setUpdate((prev) => (prev ? { ...prev, state: "error", error: msg } : prev));
      } else if (fresh.state !== "error") {
        setUpdate({ ...fresh, state: "error", error: msg });
      }
    } finally {
      startingInstallRef.current = false;
      setStartingInstall(false);
    }
  }, [loadStatus, toast]);

  // 监听全局打开更新弹窗事件（仪表盘版本号、标题栏胶囊、登录 426 提示）
  useEffect(() => {
    if (typeof window === "undefined") return;
    const onOpen = (evt: Event) => {
      const detail = (evt as CustomEvent<OpenUpdaterOptions>).detail;
      if (detail?.required) {
        setForcedByLogin(true);
        setForcedMinVersion(detail.minVersion ?? null);
      } else {
        setForcedByLogin(false);
        setForcedMinVersion(null);
      }
      setOpen(true);
      if (detail?.check) {
        void checkNow(true);
      } else {
        void loadStatus();
      }
    };
    window.addEventListener(OPEN_UPDATER_EVENT, onOpen);
    return () => window.removeEventListener(OPEN_UPDATER_EVENT, onOpen);
  }, [checkNow, loadStatus]);

  // 关闭弹窗时清理登录页 426 触发的强制标记
  useEffect(() => {
    if (!open) {
      setForcedByLogin(false);
      setForcedMinVersion(null);
    }
  }, [open]);

  // 切入已就绪工作台且服务端未要求强制升级时，自动清理登录页残留的强制标记
  useEffect(() => {
    if (enabled && !relayUpdateRequired && !update?.required) {
      setForcedByLogin(false);
      setForcedMinVersion(null);
    }
  }, [enabled, relayUpdateRequired, update?.required]);

  // 云端版本策略解除强制要求时同步刷新本地更新快照，避免残留旧 required 状态
  const prevRelayPolicyRef = useRef({
    required: relayUpdateRequired,
    minVersion: relayMinVersion,
  });
  useEffect(() => {
    const prev = prevRelayPolicyRef.current;
    const changed =
      prev.required !== relayUpdateRequired || prev.minVersion !== relayMinVersion;
    prevRelayPolicyRef.current = {
      required: relayUpdateRequired,
      minVersion: relayMinVersion,
    };
    if (enabled && changed && !relayUpdateRequired) {
      void loadStatus();
    }
  }, [enabled, relayUpdateRequired, relayMinVersion, loadStatus]);

  // 启动后延迟静默检查一次 GitHub Releases
  useEffect(() => {
    if (!enabled || autoCheckedRef.current) return;
    autoCheckedRef.current = true;
    const timer = window.setTimeout(() => {
      void loadStatus().then((snap) => {
        if (!snap || !snap.checkedAt) {
          void checkNow(true);
        }
      });
    }, 3000);
    return () => window.clearTimeout(timer);
  }, [enabled, loadStatus, checkNow]);

  // 服务端要求强制升级时自动弹出更新窗口并拉取 GitHub 最新包
  useEffect(() => {
    if (!relayUpdateRequired) {
      promptedRequiredRef.current = false;
      return;
    }
    if (promptedRequiredRef.current) return;
    promptedRequiredRef.current = true;
    setOpen(true);
    void checkNow(true);
  }, [relayUpdateRequired, relayMinVersion, checkNow]);

  // 下载 / 校验 / 安装阶段顺序轮询实时进度（避免并发重叠，并在失联时收敛停止）
  const activeStage = update?.state;
  const isInstallingFlow = isActiveInstallStage(activeStage);
  useEffect(() => {
    if (!isInstallingFlow) return;
    let cancelled = false;
    let timer: number | undefined;
    let failCount = 0;

    const poll = async () => {
      const snap = await loadStatus();
      if (cancelled) return;
      if (snap) {
        failCount = 0;
        if (!isActiveInstallStage(snap.state)) {
          return;
        }
      } else {
        failCount += 1;
        const maxFailures = updateRef.current?.state === "installing" ? 30 : 8;
        if (failCount >= maxFailures) {
          const fallbackErr =
            updateRef.current?.state === "installing"
              ? "安装程序未在预期时间内重启应用，请手动从 GitHub 下载安装"
              : "与本地更新服务失去连接，请检查服务状态后重试";
          setUpdate((prev) =>
            prev ? { ...prev, state: "error", error: fallbackErr } : prev
          );
          return;
        }
      }
      timer = window.setTimeout(() => {
        void poll();
      }, 400);
    };

    timer = window.setTimeout(() => {
      void poll();
    }, 400);

    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [isInstallingFlow, loadStatus]);

  const effectiveRequired = Boolean(
    update?.required || relayUpdateRequired || forcedByLogin
  );
  const effectiveMinVersion =
    relayMinVersion || update?.minClientVersion || forcedMinVersion || null;

  return {
    update,
    open,
    setOpen,
    close: closeModal,
    checking,
    startingInstall,
    effectiveRequired,
    effectiveMinVersion,
    checkNow,
    startInstall,
  };
}

export interface UpdateModalProps {
  open: boolean;
  update: UpdateSnapshot | null;
  checking: boolean;
  startingInstall?: boolean;
  required: boolean;
  minClientVersion?: string | null;
  fallbackVersion?: string;
  onCheck: () => void;
  onInstall: () => void;
  onClose: () => void;
}

export function UpdateModal({
  open,
  update,
  checking,
  startingInstall = false,
  required,
  minClientVersion,
  fallbackVersion,
  onCheck,
  onInstall,
  onClose,
}: UpdateModalProps) {
  const toast = useToast();
  const currentVer = update?.currentVersion || fallbackVersion || "2.1.0";
  const latestVer = update?.latestVersion || null;
  const state = update?.state || "idle";
  const isInstalling = Boolean(startingInstall) || isActiveInstallStage(state);
  const busy = checking || isInstalling;
  const hasUpdate = Boolean(update?.hasUpdate);
  const canInstall = hasUpdate && Boolean(update?.downloadUrl);
  const canAutoInstall = update ? update.canAutoInstall : true;
  const downloadUrl = update?.downloadUrl || update?.releaseUrl || GITHUB_RELEASES_LATEST_URL;
  const releaseUrl = update?.releaseUrl || GITHUB_RELEASES_LATEST_URL;
  const errorFallbackUrl = canInstall && update?.downloadUrl ? update.downloadUrl : releaseUrl;

  const checkedNoNewerRelease =
    required &&
    !checking &&
    !hasUpdate &&
    state !== "checking" &&
    state !== "error" &&
    Boolean(latestVer || update?.checkedAt || state === "up_to_date");

  const latestStillBelowMin = Boolean(
    required &&
      hasUpdate &&
      minClientVersion &&
      latestVer &&
      isVersionBelow(latestVer, minClientVersion)
  );

  const pct =
    update?.totalBytes && update.totalBytes > 0
      ? Math.min(100, Math.round((update.downloadedBytes / update.totalBytes) * 100))
      : null;

  const title = required
    ? "需要升级客户端"
    : hasUpdate
      ? "发现新版本"
      : "版本与更新";

  const openExternal = (url: string) => {
    void openExternalUrl(url).then((ok) => {
      if (!ok) toast("未能拉起系统浏览器，请手动访问 GitHub Releases", "error");
    });
  };

  return (
    <Modal
      open={open}
      width={500}
      title={title}
      closeOnBackdrop={!isInstalling}
      hideCloseButton={isInstalling}
      onEscape={() => {
        if (!isInstalling) onClose();
      }}
      onClose={() => {
        if (!isInstalling) onClose();
      }}
      footer={
        <div className="nx-row-between" style={{ width: "100%", gap: 8 }}>
          <div className="nx-row" style={{ gap: 6 }}>
            <Button size="sm" variant="ghost" disabled={busy} onClick={onCheck}>
              <IconRefresh size={14} className={checking ? "is-spinning" : ""} />
              检查更新
            </Button>
            <Button size="sm" variant="ghost" onClick={() => openExternal(releaseUrl)}>
              <IconExternalLink size={14} />
              GitHub
            </Button>
          </div>

          <div className="nx-row" style={{ gap: 8 }}>
            {!isInstalling && (
              <Button size="sm" onClick={onClose}>
                {required ? "关闭" : "稍后"}
              </Button>
            )}
            {(hasUpdate || required) && canAutoInstall ? (
              <Button
                size="sm"
                variant="primary"
                disabled={busy || !canInstall}
                onClick={onInstall}
              >
                <IconDownload size={14} />
                {state === "downloading"
                  ? "下载中…"
                  : state === "verifying"
                    ? "校验中…"
                    : state === "installing"
                      ? "安装中…"
                      : startingInstall
                        ? "启动中…"
                        : "立即更新并重启"}
              </Button>
            ) : (hasUpdate || required) ? (
              <Button
                size="sm"
                variant="primary"
                disabled={busy || !canInstall}
                onClick={() => openExternal(downloadUrl)}
              >
                <IconDownload size={14} />
                GitHub 直链下载
              </Button>
            ) : null}
          </div>
        </div>
      }
    >
      <div className="nx-col" style={{ gap: 14 }}>
        <div className="upd-strip">
          <div className="nx-row" style={{ gap: 8 }}>
            <span className="nx-muted" style={{ fontSize: 12 }}>当前版本</span>
            <Badge tone="neutral">v{currentVer}</Badge>
          </div>
          {latestVer ? (
            <div className="nx-row" style={{ gap: 8 }}>
              <span className="nx-muted" style={{ fontSize: 12 }}>GitHub 最新</span>
              <Badge tone={hasUpdate ? "brand" : "success"}>v{latestVer}</Badge>
            </div>
          ) : (
            <span className="nx-muted" style={{ fontSize: 12 }}>
              {checking ? "正在查询 GitHub Releases…" : "点击左下角检查最新版本"}
            </span>
          )}
        </div>

        {required && (
          <div className="upd-alert is-warning">
            {checkedNoNewerRelease
              ? minClientVersion
                ? `GitHub 尚未发布满足 v${minClientVersion} 的新版，请等待发版或联系管理员`
                : "GitHub 尚未发布满足服务端要求的新版，请等待发版或联系管理员"
              : minClientVersion
                ? `云端服务要求客户端版本不低于 v${minClientVersion}，请完成升级后继续使用`
                : "云端服务要求升级至新版客户端后继续使用"}
          </div>
        )}

        {latestStillBelowMin && (
          <div className="upd-alert">
            {`当前 GitHub 最新版为 v${latestVer}，仍低于服务端要求的 v${minClientVersion}`}
          </div>
        )}

        {state === "downloading" && (
          <div className="upd-progress">
            <div className="nx-row-between" style={{ fontSize: 12 }}>
              <span className="nx-strong">正在下载 {update?.fileName || "更新包"}</span>
              <span className="nx-muted" style={{ fontVariantNumeric: "tabular-nums" }}>
                {formatByteSize(update?.downloadedBytes ?? 0)}
                {update?.totalBytes ? ` / ${formatByteSize(update.totalBytes)}` : ""}
                {pct !== null ? ` · ${pct}%` : ""}
              </span>
            </div>
            <div className="upd-progress__track">
              <div
                className="upd-progress__fill"
                style={{ width: `${pct ?? 35}%` }}
              />
            </div>
          </div>
        )}

        {state === "verifying" && (
          <div className="upd-alert">正在校验 SHA-256 完整性，请稍候…</div>
        )}

        {state === "installing" && (
          <div className="upd-alert">校验通过，正在静默替换并重启 Nexus MCP…</div>
        )}

        {state === "installed_dry_run" && (
          <div className="upd-alert">校验与预演安装已完成（干跑模式未退出进程）</div>
        )}

        {state === "error" && update?.error && (
          <div className="upd-alert is-danger">
            <span>{update.error}</span>
            <button
              type="button"
              className="st-cell-link"
              onClick={() => openExternal(errorFallbackUrl)}
            >
              {canInstall ? "改用 GitHub 直链下载" : "前往 GitHub Releases"}
            </button>
          </div>
        )}

        {!required && state === "up_to_date" && (
          <span className="nx-muted" style={{ fontSize: 12.5 }}>
            当前已是最新正式版本，无需更新
          </span>
        )}

        {update?.releaseNotes && (
          <div className="nx-field">
            <span className="nx-field-label">更新说明</span>
            <pre className="upd-notes">{update.releaseNotes}</pre>
          </div>
        )}
      </div>
    </Modal>
  );
}
