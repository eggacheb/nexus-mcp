import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  apiGet,
  apiPost,
  type SettingsPayload,
  type StatusPayload,
} from "../lib/api";
import { IconPower } from "../components/Icons";
import {
  Button,
  Card,
  CardHead,
  ConfirmDialog,
  InfoTip,
  NumberStepper,
  PageHead,
  Segmented,
  Select,
  SettingRow,
  useToast,
} from "../components/ui";
import { HistoryRetentionSection } from "../features/settings/HistoryRetentionSection";

const LOG_LEVEL_OPTIONS = [
  { value: "info", label: "标准" },
  { value: "warn", label: "警告" },
  { value: "error", label: "错误" },
  { value: "debug", label: "调试" },
];

const INGRESS_OPTIONS: { value: "google" | "any"; label: string }[] = [
  { value: "google", label: "官方白名单" },
  { value: "any", label: "任意客户端" },
];

const TOOL_ANNOTATION_MODE_OPTIONS: {
  value: "standard" | "balanced" | "full";
  label: string;
}[] = [
  { value: "standard", label: "严格" },
  { value: "balanced", label: "均衡" },
  { value: "full", label: "全量" },
];

function serializeEditableSettings(s: SettingsPayload | null): string {
  if (!s) return "";
  return JSON.stringify({
    shell: s.shell,
    logLevel: s.logLevel,
    ingressMode: s.ingressMode,
    toolAnnotationMode: s.toolAnnotationMode ?? "balanced",
    defaultTimeoutMs: s.defaultTimeoutMs,
    historyRetentionDays: s.historyRetentionDays ?? 7,
    logRetentionDays: s.logRetentionDays ?? 7,
    autoArchiveIdleHours: s.autoArchiveIdleHours ?? 24,
  });
}

export function AdvancedPage({
  active = true,
  status,
  onRefresh,
  onOpenHistory,
  tabSwitcher,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  status?: StatusPayload | null;
  onRefresh: () => void;
  onOpenHistory?: () => void;
  tabSwitcher?: React.ReactNode;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const isRemoteMode = !status || Boolean(status.remoteAdminMode);
  const isPureRelay = Boolean(status?.localExecutorDisabled);
  const isTenantSpace = Boolean(status?.tenantSlug);
  const canEditRuntimePolicy = !isRemoteMode || isPureRelay;
  const canEditIngressMode = !isRemoteMode || (isPureRelay && !isTenantSpace);
  const [settings, setSettings] = useState<SettingsPayload | null>(null);
  const [savedSnapshot, setSavedSnapshot] = useState("");
  const savedSnapshotRef = useRef("");
  savedSnapshotRef.current = savedSnapshot;
  const loadSeqRef = useRef(0);
  const [savingSettings, setSavingSettings] = useState(false);
  const [confirmShutdown, setConfirmShutdown] = useState(false);

  const loadSettings = useCallback(
    async (manual = false) => {
      const seq = ++loadSeqRef.current;
      try {
        const st = await apiGet<SettingsPayload>("/api/settings");
        if (seq !== loadSeqRef.current) return;
        const curSnap = savedSnapshotRef.current;
        setSettings((prev) =>
          prev && curSnap && serializeEditableSettings(prev) !== curSnap ? prev : st
        );
        if (!curSnap) {
          const nextSnap = serializeEditableSettings(st);
          savedSnapshotRef.current = nextSnap;
          setSavedSnapshot(nextSnap);
        }
      } catch (err) {
        if (seq !== loadSeqRef.current) return;
        if (manual) toast((err as Error).message, "error");
      }
    },
    [toast]
  );

  useEffect(() => {
    void loadSettings(false);
  }, [loadSettings]);

  const settingsDirty = useMemo(
    () => Boolean(settings) && serializeEditableSettings(settings) !== savedSnapshot,
    [settings, savedSnapshot]
  );

  const handleSaveSettings = async () => {
    if (!settings) return;
    setSavingSettings(true);
    try {
      const historyRetentionDays = settings.historyRetentionDays ?? 7;
      const logRetentionDays = settings.logRetentionDays ?? 7;
      const autoArchiveIdleHours = settings.autoArchiveIdleHours ?? 24;
      const payload: Record<string, unknown> = {
        logLevel: settings.logLevel,
        defaultTimeoutMs: settings.defaultTimeoutMs,
        historyRetentionDays,
        logRetentionDays,
        autoArchiveIdleHours,
      };
      if (canEditRuntimePolicy) {
        payload.shell = settings.shell;
        payload.toolAnnotationMode = settings.toolAnnotationMode ?? "balanced";
      }
      if (canEditIngressMode) {
        payload.ingressMode = settings.ingressMode;
      }
      await apiPost("/api/settings", payload);
      const updated: SettingsPayload = {
        ...settings,
        historyRetentionDays,
        logRetentionDays,
        autoArchiveIdleHours,
      };
      loadSeqRef.current += 1;
      setSettings(updated);
      const nextSnap = serializeEditableSettings(updated);
      savedSnapshotRef.current = nextSnap;
      setSavedSnapshot(nextSnap);
      toast("运行参数已保存", "success");
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSavingSettings(false);
    }
  };

  const handleShutdown = async () => {
    try {
      setConfirmShutdown(false);
      await apiPost("/api/shutdown", { includeTunnel: true });
      toast("已发送退出指令", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const shellOptions = (settings?.supportedShells ?? ["git-bash", "pwsh"]).map((sh) => ({
    value: sh,
    label: sh,
  }));

  const headActionsContent = (
    <>
      {!isRemoteMode && (
        <Button
          variant="ghost"
          className="nx-btn--hover-danger"
          onClick={() => setConfirmShutdown(true)}
        >
          <IconPower size={15} />
          退出服务
        </Button>
      )}
      <Button
        variant={settingsDirty ? "primary" : "standard"}
        disabled={savingSettings || !settingsDirty}
        onClick={() => void handleSaveSettings()}
      >
        {savingSettings ? "保存中…" : "保存"}
      </Button>
    </>
  );

  const useExternalHead = headMetaSlot !== undefined || headActionsSlot !== undefined;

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

      {!useExternalHead && <PageHead meta={tabSwitcher} actions={headActionsContent} />}

      <Card>
        <CardHead title="执行与安全" />
        {isRemoteMode && !isPureRelay && (
          <div className="st-banner" style={{ marginBottom: 12 }}>
            <span className="nx-muted">
              远程模式：门禁、Shell 与工具注解仅限本机修改
            </span>
          </div>
        )}
        {settings ? (
          <div className="st-setting-list">
            {canEditIngressMode && (
              <SettingRow
                title={
                  <>
                    <span>入口门禁</span>
                    <InfoTip
                      label="入口门禁"
                      summary="限制允许通过公网接入主控的 MCP 客户端来源"
                      items={[
                        {
                          label: "官方白名单",
                          desc: "仅放行 Google 云端 IP 与 UA（推荐 Gemini 网页版），非授权探测回 404 隐身",
                        },
                        {
                          label: "任意客户端",
                          desc: "放行任何持有有效 OAuth / Bearer 令牌的 MCP 客户端（兼容 Claude、ChatGPT 等）",
                        },
                      ]}
                    />
                  </>
                }
              >
                <Segmented
                  size="sm"
                  value={settings.ingressMode === "any" ? "any" : "google"}
                  options={INGRESS_OPTIONS}
                  onChange={(ingressMode) => setSettings({ ...settings, ingressMode })}
                />
              </SettingRow>
            )}

            {canEditRuntimePolicy && (
              <>
                <SettingRow
                  title={
                    <>
                      <span>子代理工具注解</span>
                      <InfoTip
                        label="子代理工具注解"
                        summary="控制 tools/list 的 readOnlyHint 声明，决定客户端是否免弹窗自动调用"
                        items={[
                          {
                            label: "严格",
                            desc: "仅 read / glob / grep / job_output 标为只读，其余工具均需客户端确认",
                          },
                          {
                            label: "均衡（默认）",
                            desc: "额外放行 target_bind 与 bash，高危命令由命令闸门与审批小窗兜底",
                          },
                          {
                            label: "全量",
                            desc: "所有内置工具均标为只读免拦截，完全依赖本地命令闸门把关",
                          },
                        ]}
                      />
                    </>
                  }
                >
                  <Segmented
                    size="sm"
                    value={
                      settings.toolAnnotationMode === "standard" ||
                      settings.toolAnnotationMode === "full"
                        ? settings.toolAnnotationMode
                        : "balanced"
                    }
                    options={TOOL_ANNOTATION_MODE_OPTIONS}
                    onChange={(toolAnnotationMode) =>
                      setSettings({ ...settings, toolAnnotationMode })
                    }
                  />
                </SettingRow>

                <SettingRow
                  title={
                    <>
                      <span>默认 Shell</span>
                      <InfoTip
                        label="默认 Shell"
                        summary="bash 工具与后台进程默认使用的终端解释器"
                        items={[
                          {
                            label: "auto",
                            desc: "自动探测本机可用终端，Windows 优先 git-bash / pwsh / cmd，macOS 与 Linux 优先 zsh / bash",
                          },
                          {
                            label: "指定解释器",
                            desc: "强制锁定为所选终端，避免不同环境下的命令语法差异",
                          },
                        ]}
                      />
                    </>
                  }
                >
                  <Select
                    size="sm"
                    minWidth={168}
                    value={settings.shell}
                    options={shellOptions}
                    onChange={(shell) => setSettings({ ...settings, shell })}
                  />
                </SettingRow>
              </>
            )}

            <SettingRow
              title={
                <>
                  <span>前台超时转后台</span>
                  <InfoTip
                    label="前台超时转后台"
                    summary="前台执行 bash 超时未退出时，自动转入后台继续运行并返回 jobId，避免长任务阻塞会话或触发客户端超时"
                  />
                </>
              }
            >
              <NumberStepper
                value={Math.max(1, Math.round(settings.defaultTimeoutMs / 1000))}
                step={5}
                min={1}
                max={600}
                unit="秒"
                onChange={(sec) => setSettings({ ...settings, defaultTimeoutMs: sec * 1000 })}
              />
            </SettingRow>

            <SettingRow title="日志级别">
              <Select
                size="sm"
                minWidth={168}
                value={settings.logLevel}
                options={LOG_LEVEL_OPTIONS}
                onChange={(logLevel) => setSettings({ ...settings, logLevel })}
              />
            </SettingRow>
          </div>
        ) : (
          <div
            className="nx-muted"
            style={{ minHeight: 200, display: "flex", alignItems: "center" }}
          >
            正在加载…
          </div>
        )}
      </Card>

      {settings && (
        <HistoryRetentionSection
          policy={{
            autoArchiveIdleHours: settings.autoArchiveIdleHours ?? 24,
            logRetentionDays: settings.logRetentionDays ?? 7,
            historyRetentionDays: settings.historyRetentionDays ?? 7,
          }}
          onChangePolicy={(patch) => setSettings((prev) => (prev ? { ...prev, ...patch } : prev))}
          onPolicySaved={(saved) => {
            setSettings((prev) => {
              if (!prev) return prev;
              const next = { ...prev, ...saved };
              const nextSnap = serializeEditableSettings(next);
              savedSnapshotRef.current = nextSnap;
              setSavedSnapshot(nextSnap);
              return next;
            });
            onRefresh();
          }}
          onAfterHistoryMutate={() => void loadSettings(false)}
          onOpenHistory={onOpenHistory}
        />
      )}

      <ConfirmDialog
        open={confirmShutdown}
        title="退出 Nexus MCP"
        message="确认停止 MCP 服务端、执行器与内置隧道并关闭本面板？"
        confirmLabel="确认退出"
        danger
        onConfirm={() => void handleShutdown()}
        onCancel={() => setConfirmShutdown(false)}
      />
    </div>
  );
}
