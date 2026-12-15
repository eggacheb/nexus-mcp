import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  apiGet,
  apiPost,
  parseCommandPolicyJson,
  serializeCommandPolicyJson,
} from "../lib/api";
import type { SettingsPayload, UpstreamItem, UpstreamsSnapshot } from "../lib/api";
import { IconPlus, IconPower, IconRefresh, IconSearch, IconTrash } from "../components/Icons";
import {
  Badge,
  Button,
  Card,
  CardHead,
  CodeTag,
  ConfirmDialog,
  Modal,
  NumberStepper,
  PageHead,
  Segmented,
  Select,
  SettingRow,
  StatusIndicator,
  Switch,
  TableCard,
  TextInput,
  useToast,
} from "../components/ui";
import { CommandPolicySection } from "../features/advanced/CommandPolicySection";
import { HistoryRetentionSection } from "../features/advanced/HistoryRetentionSection";

const LOG_LEVEL_OPTIONS = [
  { value: "info", label: "标准 (info)", hint: "常规运行日志" },
  { value: "warn", label: "警告 (warn)", hint: "仅警告与错误" },
  { value: "error", label: "错误 (error)", hint: "仅错误输出" },
  { value: "debug", label: "调试 (debug)", hint: "完整排查输出" },
];

const INGRESS_OPTIONS: { value: "google" | "any"; label: string }[] = [
  { value: "google", label: "官方白名单" },
  { value: "any", label: "任意客户端" },
];

function serializeEditableSettings(s: SettingsPayload | null): string {
  if (!s) return "";
  return JSON.stringify({
    shell: s.shell,
    logLevel: s.logLevel,
    ingressMode: s.ingressMode,
    defaultTimeoutMs: s.defaultTimeoutMs,
    commandPolicy: serializeCommandPolicyJson(parseCommandPolicyJson(s.commandPolicy)),
    historyRetentionDays: s.historyRetentionDays ?? 7,
  });
}

export function AdvancedPage({
  active = true,
  onRefresh,
  tabSwitcher,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  onRefresh: () => void;
  tabSwitcher?: React.ReactNode;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const [settings, setSettings] = useState<SettingsPayload | null>(null);
  const [savedSnapshot, setSavedSnapshot] = useState("");
  const savedSnapshotRef = useRef("");
  savedSnapshotRef.current = savedSnapshot;
  const [upstreams, setUpstreams] = useState<UpstreamItem[]>([]);
  const [logs, setLogs] = useState<string[]>([]);
  const [logQuery, setLogQuery] = useState("");
  const [savingSettings, setSavingSettings] = useState(false);
  const [refreshingLogs, setRefreshingLogs] = useState(false);
  const [refreshingUpstreams, setRefreshingUpstreams] = useState(false);
  const [togglingUpstreamIds, setTogglingUpstreamIds] = useState<Record<string, boolean>>({});

  const [upModal, setUpModal] = useState(false);
  const [upId, setUpId] = useState("");
  const [upUrl, setUpUrl] = useState("");
  const [upPrefix, setUpPrefix] = useState("");
  const [creatingUpstream, setCreatingUpstream] = useState(false);
  const [confirmShutdown, setConfirmShutdown] = useState(false);

  const loadAll = useCallback(
    async (manual = false) => {
      if (manual) setRefreshingLogs(true);
      try {
        const [st, up, lg] = await Promise.all([
          apiGet<SettingsPayload>("/api/settings"),
          apiGet<UpstreamsSnapshot>("/api/upstreams"),
          apiGet<{ lines?: string[]; text?: string }>("/api/logs"),
        ]);
        const curSnap = savedSnapshotRef.current;
        setSettings((prev) => (prev && curSnap && serializeEditableSettings(prev) !== curSnap ? prev : st));
        if (!curSnap) {
          const nextSnap = serializeEditableSettings(st);
          savedSnapshotRef.current = nextSnap;
          setSavedSnapshot(nextSnap);
        }
        setUpstreams(up.upstreams ?? up.servers ?? []);
        if (Array.isArray(lg.lines)) setLogs(lg.lines);
        else if (typeof lg.text === "string") setLogs(lg.text.split(/\r?\n/));
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        if (manual) setRefreshingLogs(false);
      }
    },
    [toast]
  );

  useEffect(() => {
    void loadAll(false);
  }, [loadAll]);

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
      await apiPost("/api/settings", {
        shell: settings.shell,
        logLevel: settings.logLevel,
        ingressMode: settings.ingressMode,
        defaultTimeoutMs: settings.defaultTimeoutMs,
        commandPolicy: normalizedPolicy,
        historyRetentionDays: settings.historyRetentionDays ?? 7,
      });
      const updated = {
        ...settings,
        commandPolicy: normalizedPolicy,
        historyRetentionDays: settings.historyRetentionDays ?? 7,
      };
      setSettings(updated);
      setSavedSnapshot(serializeEditableSettings(updated));
      toast("运行参数、命令策略与清理周期已保存", "success");
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSavingSettings(false);
    }
  };

  const handleCreateUpstream = async () => {
    if (creatingUpstream) return;
    if (!upId.trim() || !upUrl.trim()) {
      toast("ID 和 URL 不能为空", "error");
      return;
    }
    setCreatingUpstream(true);
    try {
      const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/create", {
        id: upId.trim(),
        url: upUrl.trim(),
        ...(upPrefix.trim() ? { prefix: upPrefix.trim() } : {}),
        enabled: true,
      });
      setUpstreams(res.upstreams ?? res.servers ?? []);
      setUpModal(false);
      setUpId("");
      setUpUrl("");
      setUpPrefix("");
      toast("已添加上游 MCP", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setCreatingUpstream(false);
    }
  };

  const handleToggleUpstream = async (id: string, enabled: boolean) => {
    setTogglingUpstreamIds((prev) => ({ ...prev, [id]: true }));
    try {
      const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/toggle", { id, enabled });
      setUpstreams(res.upstreams ?? res.servers ?? []);
      toast(enabled ? `已启用 ${id}` : `已停用 ${id}`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setTogglingUpstreamIds((prev) => {
        const next = { ...prev };
        delete next[id];
        return next;
      });
    }
  };

  const handleDeleteUpstream = async (id: string) => {
    try {
      const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/delete", { id });
      setUpstreams(res.upstreams ?? res.servers ?? []);
      toast(`已删除上游 ${id}`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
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

  const filteredLogs = logQuery.trim()
    ? logs.filter((l) => l.toLowerCase().includes(logQuery.trim().toLowerCase()))
    : logs;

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
        className="vgo-btn--hover-danger"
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
        createPortal(<div className="nx-row vgo-fade-in">{headMetaContent}</div>, headMetaSlot)}
      {active &&
        headActionsSlot &&
        createPortal(
          <div className="nx-row vgo-fade-in">{headActionsContent}</div>,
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

      {/* 固定占位卡片，消除异步加载完成后插入卡片推跳下方表格的 CLS 抖动 */}
      <Card>
        <CardHead title="执行与安全参数" />
        {settings ? (
          <div className="st-setting-list">
            <SettingRow
              title="入站来源限制"
              desc="限制允许通过公网接入主控的 MCP 客户端来源"
            >
              <Segmented
                size="sm"
                value={settings.ingressMode === "any" ? "any" : "google"}
                options={INGRESS_OPTIONS}
                onChange={(ingressMode) => setSettings({ ...settings, ingressMode })}
              />
            </SettingRow>

            <SettingRow
              title="默认解释器 (Shell)"
              desc="命令执行与后台进程默认使用的终端环境"
            >
              <Select
                size="sm"
                minWidth={168}
                value={settings.shell}
                options={shellOptions}
                onChange={(shell) => setSettings({ ...settings, shell })}
              />
            </SettingRow>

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

            <SettingRow
              title="日志输出级别"
              desc="控制服务端运行日志记录粒度"
            >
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
          <div className="nx-muted" style={{ minHeight: 224, display: "flex", alignItems: "center" }}>
            正在加载运行参数…
          </div>
        )}
      </Card>

      {settings && (
        <>
          <CommandPolicySection
            policy={parsedPolicy}
            onChange={(nextPolicy) =>
              setSettings({
                ...settings,
                commandPolicy: serializeCommandPolicyJson(nextPolicy),
              })
            }
          />

          <HistoryRetentionSection
            retentionDays={settings.historyRetentionDays ?? 7}
            onChangeRetentionDays={(days) =>
              setSettings({
                ...settings,
                historyRetentionDays: days,
              })
            }
            onAfterHistoryMutate={() => void loadAll(false)}
          />
        </>
      )}

      {/* 上游 MCP 聚合表格卡片 */}
      <TableCard
        barLeft={
          <>
            <strong>上游 MCP 聚合</strong>
            <span className="nx-muted">
              {upstreams.length > 0
                ? `已配置 ${upstreams.length} 个外部上游`
                : "未配置外部上游，可将其他 MCP 服务聚合至本主控统一暴露"}
            </span>
          </>
        }
        barRight={
          <>
            {upstreams.length > 0 && (
              <Button
                size="xs"
                variant="ghost"
                disabled={refreshingUpstreams}
                onClick={async () => {
                  setRefreshingUpstreams(true);
                  try {
                    const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/refresh", {});
                    setUpstreams(res.upstreams ?? res.servers ?? []);
                    toast("已刷新全部上游", "success");
                  } catch (err) {
                    toast((err as Error).message, "error");
                  } finally {
                    setRefreshingUpstreams(false);
                  }
                }}
              >
                <IconRefresh size={13} className={refreshingUpstreams ? "is-spinning" : ""} />
                刷新
              </Button>
            )}
            <Button
              size="xs"
              variant={upstreams.length > 0 ? "primary" : "standard"}
              onClick={() => setUpModal(true)}
            >
              <IconPlus size={14} />
              添加上游
            </Button>
          </>
        }
      >
        {upstreams.length > 0 && (
          <div className="st-table-wrap">
            <table className="st-table">
              <thead>
                <tr>
                  <th>上游 ID</th>
                  <th>连接状态</th>
                  <th>工具数</th>
                  <th>端点 URL</th>
                  <th className="is-right">操作</th>
                </tr>
              </thead>
              <tbody>
                {upstreams.map((u) => (
                  <tr key={u.id} className={u.enabled ? "" : "is-muted"}>
                    <td>
                      <span className="nx-strong">{u.id}</span>
                    </td>
                    <td>
                      <StatusIndicator
                        tone={u.enabled ? (u.error ? "error" : "success") : "neutral"}
                        label={u.enabled ? (u.error ? u.error : "已连接") : "已停用"}
                      />
                    </td>
                    <td>
                      <Badge>{u.toolCount ?? 0} 个</Badge>
                    </td>
                    <td>
                      <CodeTag title={u.url}>{u.url}</CodeTag>
                    </td>
                    <td className="is-right">
                      <div className="st-table-actions" style={{ gap: 10 }}>
                        <Switch
                          checked={u.enabled}
                          busy={Boolean(togglingUpstreamIds[u.id])}
                          onChange={(v) => void handleToggleUpstream(u.id, v)}
                          label={`切换 ${u.id}`}
                        />
                        <Button
                          size="xs"
                          variant="ghost"
                          className="vgo-btn--hover-danger"
                          title={`删除上游 ${u.id}`}
                          onClick={() => void handleDeleteUpstream(u.id)}
                        >
                          <IconTrash size={14} />
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </TableCard>

      {/* 服务运行日志卡片 */}
      <Card>
        <CardHead
          title="服务运行日志"
          meta={
            filteredLogs.filter(Boolean).length > 0
              ? `${filteredLogs.filter(Boolean).length} 行`
              : undefined
          }
          trailing={
            <>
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
                onClick={() => void loadAll(true)}
              >
                <IconRefresh size={14} className={refreshingLogs ? "is-spinning" : ""} />
                刷新
              </Button>
            </>
          }
        />
        <pre className="st-code-block" style={{ maxHeight: 380 }}>
          {filteredLogs.filter(Boolean).length > 0
            ? filteredLogs.join("\n")
            : "暂无日志输出"}
        </pre>
      </Card>

      <Modal
        open={upModal}
        width={480}
        title="添加上游 MCP 服务器"
        onClose={() => setUpModal(false)}
        footer={
          <>
            <Button size="sm" onClick={() => setUpModal(false)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={creatingUpstream}
              onClick={() => void handleCreateUpstream()}
            >
              {creatingUpstream ? "添加中…" : "添加"}
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void handleCreateUpstream();
          }}
        >
          <div className="vgo-field">
            <label className="vgo-field-label" htmlFor="up-id-input">
              上游 ID
            </label>
            <TextInput
              id="up-id-input"
              autoFocus
              size="sm"
              mono
              value={upId}
              onChange={setUpId}
              placeholder="github"
            />
          </div>
          <div className="vgo-field">
            <label className="vgo-field-label" htmlFor="up-url-input">
              端点 URL
            </label>
            <TextInput
              id="up-url-input"
              size="sm"
              mono
              value={upUrl}
              onChange={setUpUrl}
              placeholder="https://mcp.example.com/mcp"
            />
          </div>
          <div className="vgo-field">
            <label className="vgo-field-label" htmlFor="up-prefix-input">
              工具名前缀（可选）
            </label>
            <TextInput
              id="up-prefix-input"
              size="sm"
              mono
              value={upPrefix}
              onChange={setUpPrefix}
              placeholder="默认使用上游 ID"
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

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
