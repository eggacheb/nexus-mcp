import { useCallback, useEffect, useState } from "react";
import {
  apiGet,
  apiPost,
  clearHistoryCategory,
  fetchHistoryStats,
  formatByteSize,
  pruneHistory,
  type HistoryClearCategory,
  type HistoryStatsData,
  type SettingsPayload,
} from "../../lib/api";
import { IconTrash } from "../../components/Icons";
import {
  Button,
  Card,
  CardHead,
  ConfirmDialog,
  InfoTip,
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
  onOpenHistory?: () => void;
}

const AUTO_ARCHIVE_OPTIONS = [
  { value: "0", label: "关闭" },
  { value: "6", label: "6 小时" },
  { value: "12", label: "12 小时" },
  { value: "24", label: "24 小时" },
  { value: "72", label: "3 天" },
  { value: "168", label: "7 天" },
];

const LOG_RETENTION_OPTIONS = [
  { value: "1", label: "1 天" },
  { value: "3", label: "3 天" },
  { value: "7", label: "7 天" },
  { value: "14", label: "14 天" },
  { value: "30", label: "30 天" },
  { value: "90", label: "90 天" },
];

const HISTORY_RETENTION_OPTIONS = [
  { value: "0", label: "永久保留" },
  { value: "3", label: "3 天" },
  { value: "7", label: "7 天" },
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
    message: "确认清空所有未置顶的已归档会话及其调用记录？置顶与活跃会话将保留，此操作不可撤销。",
    toast: "已清空未置顶归档会话",
  },
  all: {
    title: "清空全部历史记录",
    message: "确认清空全部非活跃历史会话、工具调用、后台任务及服务日志？置顶与活跃会话将保留，此操作不可撤销。",
    toast: "已清空历史记录并回收空间",
  },
};

function withCustomOption(
  presets: { value: string; label: string }[],
  currentVal: number,
  unit: string
) {
  const s = String(currentVal);
  if (presets.some((p) => p.value === s)) return presets;
  return [{ value: s, label: `${currentVal} ${unit}` }, ...presets];
}

export function HistoryRetentionSection({
  policy,
  onChangePolicy,
  onPolicySaved,
  onAfterHistoryMutate,
  onOpenHistory,
}: HistoryRetentionSectionProps) {
  const toast = useToast();
  const [stats, setStats] = useState<HistoryStatsData | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [pendingDangerClear, setPendingDangerClear] = useState<
    "archived_sessions" | "all" | null
  >(null);

  const [draft, setDraft] = useState<HistoryGovernancePolicy>({
    autoArchiveIdleHours: policy?.autoArchiveIdleHours ?? 24,
    logRetentionDays: policy?.logRetentionDays ?? 7,
    historyRetentionDays: policy?.historyRetentionDays ?? 7,
  });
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
    try {
      const [statsRes, settingsRes] = await Promise.all([
        fetchHistoryStats(),
        policy ? Promise.resolve(null) : apiGet<SettingsPayload>("/api/settings").catch(() => null),
      ]);
      if (statsRes?.stats) {
        setStats(statsRes.stats);
      }
      if (!hydrated && !policy) {
        setDraft({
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
        });
        setHydrated(true);
      }
    } catch {
      // ignore transient error
    }
  }, [hydrated, policy]);

  useEffect(() => {
    void loadStatsAndSettings();
  }, [loadStatsAndSettings]);

  const updateAndAutoSave = async (patch: Partial<HistoryGovernancePolicy>) => {
    const next = { ...draft, ...patch };
    setDraft(next);
    onChangePolicy?.(patch);
    try {
      await apiPost("/api/settings", {
        autoArchiveIdleHours: next.autoArchiveIdleHours,
        logRetentionDays: next.logRetentionDays,
        historyRetentionDays: next.historyRetentionDays,
      });
      onPolicySaved?.(next);
      toast("清理策略已更新", "success");
      void loadStatsAndSettings();
      onAfterHistoryMutate?.();
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handleRunSweepNow = async () => {
    setBusyAction("prune");
    try {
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
        archivedCnt + deletedRows + diskBytes > 0
          ? `已归档 ${archivedCnt} 个会话，清理 ${deletedRows} 条记录，释放 ${formatByteSize(diskBytes)}`
          : "当前无超期记录需要清理",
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
  const summaryMeta = stats
    ? `${formatByteSize((stats.totalBytes ?? 0) + totalDiskLogBytes)} · ${stats.sessionsCount ?? 0} 会话`
    : undefined;

  return (
    <Card>
      <CardHead
        title="存储与清理"
        meta={summaryMeta}
        trailing={
          <div className="nx-row" style={{ gap: 6 }}>
            {onOpenHistory && (
              <Button size="xs" variant="tonal" onClick={onOpenHistory}>
                查看归档
              </Button>
            )}
            <Button
              size="xs"
              variant="standard"
              disabled={busyAction !== null}
              onClick={() => void handleRunSweepNow()}
            >
              {busyAction === "prune" ? "清理中…" : "立即清理"}
            </Button>
            <Button
              size="xs"
              variant="ghost"
              className="nx-btn--hover-danger"
              disabled={busyAction !== null}
              onClick={() => setPendingDangerClear("archived_sessions")}
            >
              清空归档
            </Button>
            <Button
              size="xs"
              variant="ghost"
              className="nx-btn--hover-danger"
              disabled={busyAction !== null}
              onClick={() => setPendingDangerClear("all")}
            >
              <IconTrash size={13} />
              清空全部
            </Button>
          </div>
        }
      />

      <div className="st-setting-list">
        <SettingRow
          title={
            <>
              <span>空闲自动归档</span>
              <InfoTip
                label="空闲自动归档"
                summary="会话连续无新调用超过该时长后，自动从左侧工作区移入「历史归档」"
                items={[
                  {
                    label: "自动保护",
                    desc: "已置顶或仍有后台进程运行中的会话不会被自动归档",
                  },
                  {
                    label: "关闭",
                    desc: "永不自动归档，仅支持手动归档",
                  },
                ]}
              />
            </>
          }
        >
          <Select
            size="sm"
            minWidth={168}
            value={String(draft.autoArchiveIdleHours)}
            options={withCustomOption(AUTO_ARCHIVE_OPTIONS, draft.autoArchiveIdleHours, "小时")}
            onChange={(v) => void updateAndAutoSave({ autoArchiveIdleHours: Number(v) })}
          />
        </SettingRow>

        <SettingRow title="日志保留期">
          <Select
            size="sm"
            minWidth={168}
            value={String(draft.logRetentionDays)}
            options={withCustomOption(LOG_RETENTION_OPTIONS, draft.logRetentionDays, "天")}
            onChange={(v) => void updateAndAutoSave({ logRetentionDays: Number(v) })}
          />
        </SettingRow>

        <SettingRow
          title={
            <>
              <span>历史保留期</span>
              <InfoTip
                label="历史保留期"
                summary="已归档会话、工具调用记录与历史任务在本地数据库的最长保留天数，超期自动清理回收，置顶与活跃会话不受影响"
              />
            </>
          }
        >
          <Select
            size="sm"
            minWidth={168}
            value={String(draft.historyRetentionDays)}
            options={withCustomOption(HISTORY_RETENTION_OPTIONS, draft.historyRetentionDays, "天")}
            onChange={(v) => void updateAndAutoSave({ historyRetentionDays: Number(v) })}
          />
        </SettingRow>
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
