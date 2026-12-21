import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  apiGet,
  apiPost,
  parseCommandPolicyJson,
  serializeCommandPolicyJson,
  type SettingsPayload,
  type StatusPayload,
  type UpstreamItem,
  type UpstreamsSnapshot,
} from "../lib/api";
import {
  applyLogCursorResponse,
  buildLogsQueryUrl,
  createLogCursorState,
  isSameLogFilter,
  resetLogCursorForFilter,
  type LogCursorState,
  type LogsApiPayload,
} from "../lib/logCursor.mjs";
import { IconPower, IconRefresh, IconSearch } from "../components/Icons";
import {
  Badge,
  Button,
  Card,
  CardHead,
  ConfirmDialog,
  NumberStepper,
  PageHead,
  Segmented,
  Select,
  SettingRow,
  TableCard,
  TextInput,
  useToast,
} from "../components/ui";
import { CommandPolicySection } from "../features/advanced/CommandPolicySection";
import { UpstreamsSection } from "../features/advanced/UpstreamsSection";
import { HistoryRetentionSection } from "../features/settings/HistoryRetentionSection";

const LOG_LEVEL_OPTIONS = [
  { value: "info", label: "标准 (info)", hint: "常规服务日志" },
  { value: "warn", label: "警告 (warn)", hint: "仅警告与错误" },
  { value: "error", label: "错误 (error)", hint: "仅错误输出" },
  { value: "debug", label: "调试 (debug)", hint: "完整排查输出" },
];

const INGRESS_OPTIONS: { value: "google" | "any"; label: string }[] = [
  { value: "google", label: "官方白名单" },
  { value: "any", label: "任意客户端" },
];

const TOOL_ANNOTATION_MODE_OPTIONS: {
  value: "standard" | "balanced" | "full";
  label: string;
}[] = [
  { value: "standard", label: "严格标准" },
  { value: "balanced", label: "均衡（默认）" },
  { value: "full", label: "全量放行" },
];

function serializeEditableSettings(s: SettingsPayload | null): string {
  if (!s) return "";
  return JSON.stringify({
    shell: s.shell,
    logLevel: s.logLevel,
    ingressMode: s.ingressMode,
    toolAnnotationMode: s.toolAnnotationMode ?? "balanced",
    defaultTimeoutMs: s.defaultTimeoutMs,
    commandPolicy: serializeCommandPolicyJson(parseCommandPolicyJson(s.commandPolicy)),
    historyRetentionDays: s.historyRetentionDays ?? 7,
    logRetentionDays: s.logRetentionDays ?? 7,
    autoArchiveIdleHours: s.autoArchiveIdleHours ?? 24,
  });
}

export function AdvancedPage({
  active = true,
  status,
  onRefresh,
  tabSwitcher,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  status?: StatusPayload | null;
  onRefresh: () => void;
  tabSwitcher?: React.ReactNode;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const isRemoteMode = !status || Boolean(status.remoteAdminMode);
  const [settings, setSettings] = useState<SettingsPayload | null>(null);
  const [savedSnapshot, setSavedSnapshot] = useState("");
  const savedSnapshotRef = useRef("");
  savedSnapshotRef.current = savedSnapshot;
  const [upstreams, setUpstreams] = useState<UpstreamItem[]>([]);
  const [logs, setLogs] = useState<string[]>([]);
  const [logQuery, setLogQuery] = useState("");
  const [logLevelFilter, setLogLevelFilter] = useState("");
  const logCursorRef = useRef<LogCursorState>(createLogCursorState());
  const loadAllSeqRef = useRef(0);
  const [savingSettings, setSavingSettings] = useState(false);
  const [refreshingLogs, setRefreshingLogs] = useState(false);
  const [confirmShutdown, setConfirmShutdown] = useState(false);

  const loadLogs = useCallback(
    async (filter: { q: string; level: string }, manual = false) => {
      if (manual) setRefreshingLogs(true);
      const nextFilter = { sidsKey: "", q: filter.q.trim(), level: filter.level.trim() };
      if (!isSameLogFilter(logCursorRef.current, nextFilter)) {
        logCursorRef.current = resetLogCursorForFilter(logCursorRef.current, nextFilter);
        setLogs([]);
        if (!manual) setRefreshingLogs(false);
      }
      const gen = logCursorRef.current.generation;
      const url = buildLogsQueryUrl(logCursorRef.current, 800);
      try {
        const lg = await apiGet<LogsApiPayload>(url);
        const nextCursor = applyLogCursorResponse(logCursorRef.current, gen, lg, 2000);
        if (nextCursor !== logCursorRef.current) {
          logCursorRef.current = nextCursor;
          setLogs(nextCursor.lines);
        }
      } catch (err) {
        if (manual && gen === logCursorRef.current.generation) {
          toast((err as Error).message, "error");
        }
      } finally {
        if (manual) {
          setRefreshingLogs(false);
        }
      }
    },
    [toast]
  );

  const loadAll = useCallback(
    async (manual = false) => {
      const seq = ++loadAllSeqRef.current;
      try {
        const [st, up] = await Promise.all([
          apiGet<SettingsPayload>("/api/settings"),
          apiGet<UpstreamsSnapshot>("/api/upstreams"),
        ]);
        if (seq !== loadAllSeqRef.current) return;
        const curSnap = savedSnapshotRef.current;
        setSettings((prev) =>
          prev && curSnap && serializeEditableSettings(prev) !== curSnap ? prev : st
        );
        if (!curSnap) {
          const nextSnap = serializeEditableSettings(st);
          savedSnapshotRef.current = nextSnap;
          setSavedSnapshot(nextSnap);
        }
        setUpstreams(up.upstreams ?? up.servers ?? []);
      } catch (err) {
        if (seq !== loadAllSeqRef.current) return;
        if (manual) toast((err as Error).message, "error");
      }
    },
    [toast]
  );

  const serverInstanceKey = status ? `${status.pid}:${status.startedAt}` : "";
  const lastInstanceKeyRef = useRef(serverInstanceKey);

  useEffect(() => {
    if (
      serverInstanceKey &&
      lastInstanceKeyRef.current &&
      serverInstanceKey !== lastInstanceKeyRef.current
    ) {
      logCursorRef.current = resetLogCursorForFilter(logCursorRef.current, {
        sidsKey: "",
        q: logQuery.trim(),
        level: logLevelFilter.trim(),
      });
      setLogs([]);
      void loadLogs({ q: logQuery, level: logLevelFilter }, false);
    }
    if (serverInstanceKey) {
      lastInstanceKeyRef.current = serverInstanceKey;
    }
  }, [serverInstanceKey, loadLogs, logQuery, logLevelFilter]);

  useEffect(() => {
    void loadAll(false);
  }, [loadAll]);

  useEffect(() => {
    void loadLogs({ q: logQuery, level: logLevelFilter }, false);
  }, [loadLogs, logQuery, logLevelFilter]);

  const settingsDirty = useMemo(
    () => Boolean(settings) && serializeEditableSettings(settings) !== savedSnapshot,
    [settings, savedSnapshot]
  );

  const parsedPolicy = useMemo(
    () => parseCommandPolicyJson(settings?.commandPolicy),
    [settings?.commandPolicy]
  );

  const handleSaveSettings = async () => {
    if (!settings) return;
    setSavingSettings(true);
    try {
      const normalizedPolicy = serializeCommandPolicyJson(parsedPolicy);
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
      if (!isRemoteMode) {
        payload.shell = settings.shell;
        payload.ingressMode = settings.ingressMode;
        payload.toolAnnotationMode = settings.toolAnnotationMode ?? "balanced";
        payload.commandPolicy = normalizedPolicy;
      }
      await apiPost("/api/settings", payload);
      const updated: SettingsPayload = {
        ...settings,
        commandPolicy: normalizedPolicy,
        historyRetentionDays,
        logRetentionDays,
        autoArchiveIdleHours,
      };
      loadAllSeqRef.current += 1;
      setSettings(updated);
      setSavedSnapshot(serializeEditableSettings(updated));
      toast("运行参数、命令策略与自动治理周期已保存", "success");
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

  const visibleLogs = logs.filter(Boolean);

  const shellOptions = (settings?.supportedShells ?? ["git-bash", "pwsh"]).map((sh) => ({
    value: sh,
    label: sh,
  }));

  const headMetaContent = settingsDirty ? (
    <Badge tone="warning">存在未保存的参数更改</Badge>
  ) : (
    <span className="nx-muted">修改执行参数后点击右侧保存即可生效</span>
  );

  const headActionsContent = (
    <>
      <Button
        variant="ghost"
        className="nx-btn--hover-danger"
        onClick={() => setConfirmShutdown(true)}
      >
        <IconPower size={15} />
        退出服务
      </Button>
      <Button
        variant={settingsDirty ? "primary" : "standard"}
        disabled={savingSettings || !settingsDirty}
        onClick={() => void handleSaveSettings()}
      >
        {savingSettings ? "保存中…" : "保存设置"}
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
        headMetaSlot &&
        createPortal(<div className="nx-row nx-fade-in">{headMetaContent}</div>, headMetaSlot)}
      {active &&
        headActionsSlot &&
        createPortal(
          <div className="nx-row nx-fade-in">{headActionsContent}</div>,
          headActionsSlot
        )}

      {!useExternalHead && (
        <PageHead
          meta={
            <>
              {tabSwitcher}
              {headMetaContent}
            </>
          }
          actions={headActionsContent}
        />
      )}

      <Card>
        <CardHead title="执行与安全参数" />
        {isRemoteMode && (
          <div className="st-banner" style={{ marginBottom: 12 }}>
            <span className="nx-muted">
              当前处于远程管理模式：入口门禁、默认解释器（Shell）、子代理工具注解模式与命令闸门仅限在服务端本机面板修改。
            </span>
          </div>
        )}
        {settings ? (
          <div className="st-setting-list">
            {!isRemoteMode && (
              <>
                <SettingRow title="入站来源限制" desc="限制允许通过公网接入主控的 MCP 客户端来源">
                  <Segmented
                    size="sm"
                    value={settings.ingressMode === "any" ? "any" : "google"}
                    options={INGRESS_OPTIONS}
                    onChange={(ingressMode) => setSettings({ ...settings, ingressMode })}
                  />
                </SettingRow>

                <SettingRow
                  title="子代理工具注解模式"
                  desc="控制 tools/list 的 readOnlyHint：均衡档额外对子代理放行 target_bind 与 bash（由命令闸门与审批小窗兜底）"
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

                <SettingRow title="默认解释器 (Shell)" desc="命令执行与后台进程默认使用的终端环境">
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
              title="前台命令超时"
              desc="前台命令超过该时长未结束时，自动平滑转入后台进程继续运行"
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

            <SettingRow title="日志输出级别" desc="控制服务端服务日志记录粒度">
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
            style={{ minHeight: 224, display: "flex", alignItems: "center" }}
          >
            正在加载运行参数…
          </div>
        )}
      </Card>

      {settings && (
        <>
          {!isRemoteMode && (
            <CommandPolicySection
              policy={parsedPolicy}
              onChange={(nextPolicy) =>
                setSettings({
                  ...settings,
                  commandPolicy: serializeCommandPolicyJson(nextPolicy),
                })
              }
            />
          )}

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
                setSavedSnapshot(serializeEditableSettings(next));
                return next;
              });
              onRefresh();
            }}
            onAfterHistoryMutate={() => void loadAll(false)}
          />
        </>
      )}

      <UpstreamsSection upstreams={upstreams} setUpstreams={setUpstreams} />

      <TableCard
        barLeft={
          <>
            <strong>服务日志</strong>
            {visibleLogs.length > 0 && (
              <span className="nx-muted">{visibleLogs.length} 行</span>
            )}
          </>
        }
        barRight={
          <>
            <Select
              size="sm"
              minWidth={112}
              value={logLevelFilter}
              options={[
                { value: "", label: "全部级别" },
                { value: "debug", label: "debug" },
                { value: "info", label: "info" },
                { value: "warn", label: "warn" },
                { value: "error", label: "error" },
              ]}
              onChange={setLogLevelFilter}
            />
            <TextInput
              size="sm"
              prefix={<IconSearch size={14} />}
              placeholder="筛选日志…"
              value={logQuery}
              onChange={setLogQuery}
            />
            <Button
              size="sm"
              variant="ghost"
              disabled={refreshingLogs}
              onClick={() => void loadLogs({ q: logQuery, level: logLevelFilter }, true)}
            >
              <IconRefresh size={14} className={refreshingLogs ? "is-spinning" : ""} />
              刷新
            </Button>
          </>
        }
      >
        <pre className="st-flush-pre" style={{ padding: "14px 20px", maxHeight: 380 }}>
          {visibleLogs.length > 0 ? visibleLogs.join("\n") : "暂无日志输出"}
        </pre>
      </TableCard>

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
