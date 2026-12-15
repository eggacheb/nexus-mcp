import { useCallback, useEffect, useMemo, useState } from "react";
import {
  apiGet,
  apiPost,
  clearHistoryCategory,
  fetchHistoryStats,
  formatByteSize,
  formatRelativeTime,
  pruneHistory,
  type HistoryClearCategory,
  type HistoryStatsData,
  type SettingsPayload,
} from "../../lib/api";
import { IconCheck, IconDatabase, IconRefresh, IconTrash } from "../../components/Icons";
import {
  Badge,
  Button,
  Card,
  CardHead,
  ConfirmDialog,
  Select,
  SettingRow,
  useToast,
} from "../../components/ui";

export interface HistoryGovernancePolicy {
  autoArchiveIdleHours: number;
  logRetentionDays: number;
  historyRetentionDays: number;
}

export interface HistoryRetentionSectionProps {
  policy?: Partial<HistoryGovernancePolicy>;
  onChangePolicy?: (patch: Partial<HistoryGovernancePolicy>) => void;
  onPolicySaved?: (saved: HistoryGovernancePolicy) => void;
  onAfterHistoryMutate?: () => void;
}

const AUTO_ARCHIVE_OPTIONS = [
  { value: "0", label: "关闭（仅手动归档）" },
  { value: "6", label: "空闲 6 小时后" },
  { value: "12", label: "空闲 12 小时后" },
  { value: "24", label: "空闲 24 小时后（推荐）" },
  { value: "72", label: "空闲 3 天后" },
  { value: "168", label: "空闲 7 天后" },
];

const LOG_RETENTION_OPTIONS = [
  { value: "1", label: "1 天" },
  { value: "3", label: "3 天" },
  { value: "7", label: "7 天（默认）" },
  { value: "14", label: "14 天" },
  { value: "30", label: "30 天" },
  { value: "90", label: "90 天" },
];

const HISTORY_RETENTION_OPTIONS = [
  { value: "0", label: "永久保留（仅手动清理）" },
  { value: "3", label: "3 天" },
  { value: "7", label: "7 天（默认）" },
  { value: "14", label: "14 天" },
  { value: "30", label: "30 天" },
  { value: "90", label: "90 天" },
  { value: "180", label: "180 天" },
  { value: "365", label: "365 天" },
];

const CLEAR_CONFIRM_META: Record<
  Extract<HistoryClearCategory, "archived_sessions" | "all">,
  { title: string; message: string; toast: string }
> = {
  archived_sessions: {
    title: "清空未置顶归档会话",
    message:
      "确认立即清空所有未置顶的已归档会话及其工具调用记录并回收 SQLite 页空间？已置顶会话与当前活跃会话将完整保留。此操作不可撤销。",
    toast: "已清空所有未置顶归档会话",
  },
  all: {
    title: "清空全部持久化历史",
    message:
      "确认立即清空全部非活跃历史会话、工具调用、已结束后台任务及磁盘运行日志？当前活跃连接与已置顶会话将被保护豁免。此操作不可撤销。",
    toast: "已清空全部历史数据并回收磁盘空间",
  },
};

function withCustomOption(
  presets: { value: string; label: string }[],
  currentVal: number,
  unit: string
) {
  const s = String(currentVal);
  if (presets.some((p) => p.value === s)) return presets;
  return [{ value: s, label: `${currentVal} ${unit}（自定义）` }, ...presets];
}

export function HistoryRetentionSection({
  policy,
  onChangePolicy,
  onPolicySaved,
  onAfterHistoryMutate,
}: HistoryRetentionSectionProps) {
  const toast = useToast();
  const [stats, setStats] = useState<HistoryStatsData | null>(null);
  const [loadingStats, setLoadingStats] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [pendingDangerClear, setPendingDangerClear] = useState<
    "archived_sessions" | "all" | null
  >(null);

  const [draft, setDraft] = useState<HistoryGovernancePolicy>({
    autoArchiveIdleHours: policy?.autoArchiveIdleHours ?? 24,
    logRetentionDays: policy?.logRetentionDays ?? 7,
    historyRetentionDays: policy?.historyRetentionDays ?? 7,
  });
  const [saved, setSaved] = useState<HistoryGovernancePolicy>(draft);
  const [hydrated, setHydrated] = useState(Boolean(policy));

  useEffect(() => {
    if (!policy) return;
    setDraft((prev) => ({
      autoArchiveIdleHours: policy.autoArchiveIdleHours ?? prev.autoArchiveIdleHours,
      logRetentionDays: policy.logRetentionDays ?? prev.logRetentionDays,
      historyRetentionDays: policy.historyRetentionDays ?? prev.historyRetentionDays,
    }));
  }, [policy]);

  const loadStatsAndSettings = useCallback(async () => {
    setLoadingStats(true);
    try {
      const [statsRes, settingsRes] = await Promise.all([
        fetchHistoryStats(),
        policy ? Promise.resolve(null) : apiGet<SettingsPayload>("/api/settings").catch(() => null),
      ]);
      if (statsRes?.stats) {
        setStats(statsRes.stats);
      }
      const nextSaved: HistoryGovernancePolicy = {
        autoArchiveIdleHours:
          settingsRes?.autoArchiveIdleHours ??
          statsRes?.autoArchiveIdleHours ??
          statsRes?.stats?.autoArchiveIdleHours ??
          24,
        logRetentionDays:
          settingsRes?.logRetentionDays ??
          statsRes?.logRetentionDays ??
          statsRes?.stats?.logRetentionDays ??
          7,
        historyRetentionDays:
          settingsRes?.historyRetentionDays ?? statsRes?.stats?.retentionDays ?? 7,
      };
      setSaved(nextSaved);
      if (!hydrated && !policy) {
        setDraft(nextSaved);
        setHydrated(true);
      }
    } catch {
      // ignore transient error
    } finally {
      setLoadingStats(false);
    }
  }, [hydrated, policy]);

  useEffect(() => {
    void loadStatsAndSettings();
  }, [loadStatsAndSettings]);

  const policyDirty = useMemo(
    () =>
      draft.autoArchiveIdleHours !== saved.autoArchiveIdleHours ||
      draft.logRetentionDays !== saved.logRetentionDays ||
      draft.historyRetentionDays !== saved.historyRetentionDays,
    [draft, saved]
  );

  const updateField = (patch: Partial<HistoryGovernancePolicy>) => {
    setDraft((prev) => ({ ...prev, ...patch }));
    onChangePolicy?.(patch);
  };

  const handleSavePolicy = async () => {
    setBusyAction("save");
    try {
      await apiPost("/api/settings", {
        autoArchiveIdleHours: draft.autoArchiveIdleHours,
        logRetentionDays: draft.logRetentionDays,
        historyRetentionDays: draft.historyRetentionDays,
      });
      setSaved(draft);
      onPolicySaved?.(draft);
      toast("三层自动生命周期治理策略已保存并触发后台巡检", "success");
      window.setTimeout(() => {
        void loadStatsAndSettings();
        onAfterHistoryMutate?.();
      }, 150);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusyAction(null);
    }
  };

  const handleRunSweepNow = async () => {
    setBusyAction("prune");
    try {
      if (policyDirty) {
        await apiPost("/api/settings", {
          autoArchiveIdleHours: draft.autoArchiveIdleHours,
          logRetentionDays: draft.logRetentionDays,
          historyRetentionDays: draft.historyRetentionDays,
        });
        setSaved(draft);
        onPolicySaved?.(draft);
      }
      const res = await pruneHistory();
      if (res?.stats) setStats(res.stats);
      const p = res?.pruned;
      const archivedCnt = p?.autoArchivedSessions ?? 0;
      const deletedRows =
        (p?.deletedSessions ?? 0) +
        (p?.deletedToolCalls ?? 0) +
        (p?.deletedJobs ?? 0) +
        (p?.deletedLogs ?? 0);
      const diskBytes = p?.reclaimedDiskBytes ?? res?.disk?.reclaimedBytes ?? 0;
      toast(
        `巡检完成：自动归档 ${archivedCnt} 个会话，清理 ${deletedRows} 条超期记录，回收磁盘 ${formatByteSize(diskBytes)}`,
        "success"
      );
      onAfterHistoryMutate?.();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusyAction(null);
    }
  };

  const handleClearDiskLogs = async () => {
    setBusyAction("disk_logs");
    try {
      const res = await clearHistoryCategory("disk_logs");
      if (res?.stats) setStats(res.stats);
      const reclaimed = res?.disk?.reclaimedBytes ?? 0;
      toast(
        reclaimed > 0
          ? `已清理磁盘日志与溢出缓存，回收 ${formatByteSize(reclaimed)}`
          : "磁盘日志与进程溢出目录已处于干净状态",
        "success"
      );
      onAfterHistoryMutate?.();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusyAction(null);
    }
  };

  const handleConfirmDangerClear = async () => {
    if (!pendingDangerClear) return;
    const cat = pendingDangerClear;
    setPendingDangerClear(null);
    setBusyAction(cat);
    try {
      const res = await clearHistoryCategory(cat);
      if (res?.stats) setStats(res.stats);
      toast(CLEAR_CONFIRM_META[cat].toast, "success");
      onAfterHistoryMutate?.();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusyAction(null);
    }
  };

  const diskLogs = stats?.diskLogs;
  const totalDiskLogBytes =
    (diskLogs?.diskLogBytes ?? 0) + (diskLogs?.spillOutputBytes ?? 0);
  const compressionPct =
    stats && stats.uncompressedPayloadBytes > 0
      ? Math.max(0, Math.round((stats.savedBytes / stats.uncompressedPayloadBytes) * 100))
      : 0;

  return (
    <Card>
      <CardHead
        title="历史存储与三层自动生命周期治理"
        meta="空闲自动归档（不删数据）、磁盘日志原地截断（>10 MiB 留尾 2 MiB）与 SQLite 按需压缩回收"
        badge={policyDirty ? <Badge tone="warning">策略未保存</Badge> : undefined}
        trailing={
          <Button
            size="xs"
            variant="ghost"
            disabled={loadingStats || busyAction !== null}
            onClick={() => void loadStatsAndSettings()}
          >
            <IconRefresh size={13} className={loadingStats ? "is-spinning" : ""} />
            刷新统计
          </Button>
        }
      />

      {stats && (
        <div className="hist-metrics-grid">
          <div className="hist-metric-tile">
            <span className="hist-metric-tile__k">SQLite 历史库 (DB + WAL)</span>
            <strong className="hist-metric-tile__v">{formatByteSize(stats.totalBytes)}</strong>
            <span className="hist-metric-tile__sub">
              主库 {formatByteSize(stats.dbBytes)} · WAL {formatByteSize(stats.walBytes)}
              {compressionPct > 0 ? ` · Zlib 省 ${compressionPct}%` : ""}
            </span>
          </div>

          <div className="hist-metric-tile">
            <span className="hist-metric-tile__k">磁盘日志与溢出输出 (logs + spill)</span>
            <strong className="hist-metric-tile__v">{formatByteSize(totalDiskLogBytes)}</strong>
            <span className="hist-metric-tile__sub">
              {diskLogs?.logFilesCount ?? 0} 个 .log · {diskLogs?.spillFilesCount ?? 0} 个溢出文件
            </span>
          </div>

          <div className="hist-metric-tile">
            <span className="hist-metric-tile__k">已归档 / 总会话 (含置顶数)</span>
            <strong className="hist-metric-tile__v">
              {stats.archivedSessionsCount} / {stats.sessionsCount}
            </strong>
            <span className="hist-metric-tile__sub">
              已置顶永久豁免 {stats.pinnedSessionsCount} 个
            </span>
          </div>

          <div className="hist-metric-tile">
            <span className="hist-metric-tile__k">历史子代理总数</span>
            <strong className="hist-metric-tile__v">{stats.subagentsCount}</strong>
            <span className="hist-metric-tile__sub">蜂巢并行与串行委派子代理记录</span>
          </div>

          <div className="hist-metric-tile">
            <span className="hist-metric-tile__k">历史工具调用总数</span>
            <strong className="hist-metric-tile__v">{stats.toolCallsCount}</strong>
            <span className="hist-metric-tile__sub">
              节省净荷 {formatByteSize(stats.savedBytes)} (≥1 KiB 自动压缩)
            </span>
          </div>

          <div className="hist-metric-tile">
            <span className="hist-metric-tile__k">历史任务 / 服务日志数</span>
            <strong className="hist-metric-tile__v">
              {stats.jobsCount} / {stats.logsCount}
            </strong>
            <span className="hist-metric-tile__sub">
              {stats.oldestTsMs
                ? `最早记录于 ${formatRelativeTime(stats.oldestTsMs)}`
                : "当前暂无历史记录"}
            </span>
          </div>
        </div>
      )}

      <div className="st-setting-list">
        <SettingRow
          title="1. 空闲会话自动归档"
          desc="仅自动归档非活跃、无运行中后台进程且未置顶的会话，归档后完整保留在历史归档中心，不会删除数据"
        >
          <Select
            size="sm"
            minWidth={216}
            value={String(draft.autoArchiveIdleHours)}
            options={withCustomOption(AUTO_ARCHIVE_OPTIONS, draft.autoArchiveIdleHours, "小时")}
            onChange={(v) => updateField({ autoArchiveIdleHours: Number(v) })}
          />
        </SettingRow>

        <SettingRow
          title="2. 服务日志与磁盘 .log 保留期"
          desc="自动清理超期服务日志与进程溢出缓存，活跃 .log 超过 10 MiB 时自动原地截断保留最新 2 MiB"
        >
          <Select
            size="sm"
            minWidth={216}
            value={String(draft.logRetentionDays)}
            options={withCustomOption(LOG_RETENTION_OPTIONS, draft.logRetentionDays, "天")}
            onChange={(v) => updateField({ logRetentionDays: Number(v) })}
          />
        </SettingRow>

        <SettingRow
          title="3. 历史会话与调用保留期"
          desc="清理超期的非活跃历史记录并回收 SQLite 页空间；已置顶会话永久豁免"
        >
          <Select
            size="sm"
            minWidth={216}
            value={String(draft.historyRetentionDays)}
            options={withCustomOption(HISTORY_RETENTION_OPTIONS, draft.historyRetentionDays, "天")}
            onChange={(v) => updateField({ historyRetentionDays: Number(v) })}
          />
        </SettingRow>

        <div className="hist-gov-actions">
          <div className="nx-row" style={{ gap: 8 }}>
            <Button
              size="sm"
              variant={policyDirty ? "primary" : "standard"}
              disabled={!policyDirty || busyAction !== null}
              onClick={() => void handleSavePolicy()}
            >
              <IconCheck size={14} />
              {busyAction === "save" ? "保存中…" : "保存策略"}
            </Button>
            <Button
              size="sm"
              variant="tonal"
              disabled={busyAction !== null}
              onClick={() => void handleRunSweepNow()}
            >
              <IconDatabase size={14} />
              {busyAction === "prune" ? "巡检中…" : "立即执行归档与清理巡检"}
            </Button>
          </div>

          <div className="nx-row" style={{ gap: 8 }}>
            <Button
              size="sm"
              disabled={busyAction !== null}
              onClick={() => void handleClearDiskLogs()}
            >
              {busyAction === "disk_logs" ? "清理中…" : "清理磁盘日志"}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              className="vgo-btn--hover-danger"
              disabled={busyAction !== null}
              onClick={() => setPendingDangerClear("archived_sessions")}
            >
              清空未置顶归档
            </Button>
            <Button
              size="sm"
              variant="ghost"
              className="vgo-btn--hover-danger"
              disabled={busyAction !== null}
              onClick={() => setPendingDangerClear("all")}
            >
              <IconTrash size={14} />
              清空全部历史
            </Button>
          </div>
        </div>
      </div>

      <ConfirmDialog
        open={pendingDangerClear !== null}
        title={pendingDangerClear ? CLEAR_CONFIRM_META[pendingDangerClear].title : ""}
        message={pendingDangerClear ? CLEAR_CONFIRM_META[pendingDangerClear].message : ""}
        confirmLabel="确认清空"
        danger
        onConfirm={() => void handleConfirmDangerClear()}
        onCancel={() => setPendingDangerClear(null)}
      />
    </Card>
  );
}
